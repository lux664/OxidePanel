<#
Visual check: opens the app once per view, captures the window, closes it.
Some pages show your own data, so look at the captures before you share them.
Every window is started with --view-only (no keyboard focus, no input) and a
scratch --data-dir; only processes this script started are closed.
  powershell -NoProfile -ExecutionPolicy Bypass -File scripts\visual-check.ps1 -OutDir <folder> -DataDir <scratch folder> [-Only <name pattern>] [-ScrollY <pixels>]
Do not pipe this script into `Select-Object -First`: that stops it mid-run.
#>
param(
    [string]$Exe = (Join-Path $PSScriptRoot '..\target\debug\oxidepanel.exe'),
    [Parameter(Mandatory)] [string]$OutDir,
    [Parameter(Mandatory)] [string]$DataDir,
    [string]$Only = '',
    # Pixels to show each page scrolled down (0 = top). Files get "-y<pixels>" in their name.
    [int]$ScrollY = 0
)
$capture = Join-Path $PSScriptRoot 'capture-window.ps1'
New-Item -ItemType Directory -Force $OutDir, $DataDir | Out-Null

$shots = @(
    @{ name = 'gallery-glass-light';  args = @('--page', 'app.gallery', '--theme', 'Glass', '--mode', 'light') },
    @{ name = 'gallery-glass-dark';   args = @('--page', 'app.gallery', '--theme', 'Glass', '--mode', 'dark') },
    @{ name = 'gallery-graphite';     args = @('--page', 'app.gallery', '--theme', 'Graphite') },
    @{ name = 'gallery-console';      args = @('--page', 'app.gallery', '--theme', 'Console') },
    @{ name = 'appearance-dark';      args = @('--page', 'app.appearance', '--theme', 'Glass', '--mode', 'dark') },
    @{ name = 'network-overview';     args = @('--page', 'network.overview', '--theme', 'Glass', '--mode', 'dark') },
    @{ name = 'network-dns';          args = @('--page', 'network.dns', '--theme', 'Glass', '--mode', 'dark') },
    @{ name = 'network-hosts';        args = @('--page', 'network.hosts', '--theme', 'Glass', '--mode', 'dark') },
    @{ name = 'apps-installed';      args = @('--page', 'apps.installed', '--theme', 'Glass', '--mode', 'dark') },
    @{ name = 'apps-startup';         args = @('--page', 'apps.startup', '--theme', 'Glass', '--mode', 'light') },
    @{ name = 'apps-services';        args = @('--page', 'apps.services', '--theme', 'Graphite') },
    @{ name = 'search-dns';           args = @('--query', 'dns', '--theme', 'Glass', '--mode', 'dark') },
    @{ name = 'home-dark';            args = @('--theme', 'Glass', '--mode', 'dark') },
    @{ name = 'home-graphite';        args = @('--theme', 'Graphite') },
    @{ name = 'home-console';         args = @('--theme', 'Console') },
    @{ name = 'category-network';     args = @('--category', 'network', '--theme', 'Glass', '--mode', 'dark') },
    @{ name = 'category-system';      args = @('--category', 'system', '--theme', 'Glass', '--mode', 'light') },
    @{ name = 'category-apps';        args = @('--category', 'apps', '--theme', 'Graphite') },
    @{ name = 'network-proxy';        args = @('--page', 'network.proxy', '--theme', 'Glass', '--mode', 'light') },
    @{ name = 'search-gallery';       args = @('--query', 'gallery', '--theme', 'Glass', '--mode', 'light') },
    @{ name = 'system-env-dark';      args = @('--page', 'system.env', '--theme', 'Glass', '--mode', 'dark') },
    @{ name = 'home';                 args = @('--theme', 'Glass', '--mode', 'light') },
    @{ name = 'network-overview-light'; args = @('--page', 'network.overview', '--theme', 'Glass', '--mode', 'light') },
    @{ name = 'background';           args = @('--page', 'app.background', '--theme', 'Glass', '--mode', 'dark') },
    @{ name = 'history';              args = @('--page', 'app.history', '--theme', 'Glass', '--mode', 'dark') },
    @{ name = 'system-power';         args = @('--page', 'system.power', '--theme', 'Glass', '--mode', 'dark') },
    @{ name = 'system-env';           args = @('--page', 'system.env', '--theme', 'Glass', '--mode', 'light') },
    @{ name = 'system-info';          args = @('--page', 'system.info', '--theme', 'Graphite') },
    @{ name = 'personal-colours';     args = @('--page', 'personal.colours', '--theme', 'Glass', '--mode', 'dark') },
    @{ name = 'personal-datetime';    args = @('--page', 'personal.datetime', '--theme', 'Glass', '--mode', 'light') },
    @{ name = 'personal-region';      args = @('--page', 'personal.region', '--theme', 'Glass', '--mode', 'dark') },
    @{ name = 'personal-accounts';    args = @('--page', 'personal.accounts', '--theme', 'Console') },
    @{ name = 'devices-display';      args = @('--page', 'devices.display', '--theme', 'Glass', '--mode', 'dark') },
    @{ name = 'devices-sound';        args = @('--page', 'devices.sound', '--theme', 'Glass', '--mode', 'dark') },
    @{ name = 'devices-input';        args = @('--page', 'devices.input', '--theme', 'Glass', '--mode', 'light') },
    @{ name = 'devices-printers';     args = @('--page', 'devices.printers', '--theme', 'Graphite') },
    @{ name = 'devices-bluetooth';    args = @('--page', 'devices.bluetooth', '--theme', 'Glass', '--mode', 'dark') },
    @{ name = 'help-dark';            args = @('--page', 'app.help', '--theme', 'Glass', '--mode', 'dark') },
    @{ name = 'help-light';           args = @('--page', 'app.help', '--theme', 'Glass', '--mode', 'light') },
    @{ name = 'help-console';         args = @('--page', 'app.help', '--theme', 'Console') },
    @{ name = 'tour-1';               args = @('--tour', '1', '--theme', 'Glass', '--mode', 'dark') },
    @{ name = 'tour-2-light';         args = @('--tour', '2', '--theme', 'Glass', '--mode', 'light') },
    @{ name = 'tour-3';               args = @('--tour', '3', '--theme', 'Glass', '--mode', 'dark') },
    @{ name = 'tour-3-console';       args = @('--tour', '3', '--theme', 'Console') },
    @{ name = 'tour-4';               args = @('--tour', '4', '--theme', 'Glass', '--mode', 'dark') },
    @{ name = 'tour-4-graphite';      args = @('--tour', '4', '--theme', 'Graphite') }
)
if ($Only) { $shots = $shots | Where-Object { $_.name -like $Only } }

Add-Type -Namespace OxideCheck -Name Win -MemberDefinition @'
[DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
[DllImport("user32.dll")] public static extern bool IsWindowEnabled(IntPtr hWnd);
[DllImport("user32.dll")] public static extern bool PostMessage(IntPtr hWnd, uint msg, IntPtr w, IntPtr l);
'@
$tookFocus = 0; $acceptsInput = 0
foreach ($s in $shots) {
    # --view-only: the window takes no keyboard focus and no input at all.
    $argList = @('--view-only', '--data-dir', $DataDir) + $s.args
    if ($ScrollY -gt 0) { $argList += @('--scroll-y', "$ScrollY"); $s.name = "$($s.name)-y$ScrollY" }
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $p = Start-Process -FilePath $Exe -ArgumentList $argList -PassThru
    # try/finally: the window is closed even when the caller cuts this script short
    # (piping it into `Select-Object -First 1` stops it after the first line it prints).
    try {
    $shown = $false
    for ($i = 0; $i -lt 100; $i++) {
        Start-Sleep -Milliseconds 100
        $p.Refresh()
        if ($p.HasExited) { break }
        if ($p.MainWindowHandle -ne 0) { $shown = $true; break }
    }
    $windowMs = [int]$sw.Elapsed.TotalMilliseconds
    if (-not $shown) { "{0}: NO WINDOW (exited={1}, code={2})" -f $s.name, $p.HasExited, $(if ($p.HasExited) { $p.ExitCode } else { '' }); if (-not $p.HasExited) { Stop-Process -Id $p.Id -Force }; continue }
    $hwnd = $p.MainWindowHandle
    if ([OxideCheck.Win]::GetForegroundWindow() -eq $hwnd) { $tookFocus++ }
    Start-Sleep -Milliseconds 3500   # let background loads finish and the page paint
    $p.Refresh()
    if ([OxideCheck.Win]::GetForegroundWindow() -eq $hwnd) { $tookFocus++ }
    if ([OxideCheck.Win]::IsWindowEnabled($hwnd)) { $acceptsInput++ }
    $ws = [math]::Round($p.WorkingSet64 / 1MB, 1)
    $priv = [math]::Round($p.PrivateMemorySize64 / 1MB, 1)
    try {
        # Print mode only: it reads the window's own content. A screen copy would show
        # whatever lies on top of a window that was never brought to the front.
        & $capture -ProcessId $p.Id -Out (Join-Path $OutDir "$($s.name)-print.png") -Mode Print | Out-Null
        $ok = 'captured'
    } catch { $ok = "capture failed: $_" }
    "{0}: window after {1} ms, working set {2} MB, private {3} MB, {4}" -f $s.name, $windowMs, $ws, $priv, $ok
    if (-not $p.HasExited) {
        # A disabled window refuses Process.CloseMainWindow; post the close request itself.
        $closeSent = [OxideCheck.Win]::PostMessage($hwnd, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero); if (-not $closeSent) { "  close request not delivered (main window handle: $hwnd)" }
        if ($p.WaitForExit(3000)) { "  closing the window ended the process: True" }
        else { "  closing the window ended the process: FALSE (killed it)"; Stop-Process -Id $p.Id -Force }
    }
    } finally { $p.Refresh(); if (-not $p.HasExited) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue } }
}
"windows that held the keyboard focus (must be 0): $tookFocus"
"windows that accepted input (must be 0): $acceptsInput"
"settings file written by the app: $(Test-Path (Join-Path $DataDir 'settings.toml'))"
"real app-data folder untouched: $(-not (Test-Path "$env:APPDATA\OxidePanel"))"

