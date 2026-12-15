param(
    [Parameter(Mandatory = $true)][string]$Setup,
    [switch]$Launch
)
$ErrorActionPreference = 'Stop'
$exe = (Resolve-Path $Setup).Path
$target = Join-Path $env:TEMP "Theta CI $(New-Guid)"
$shortcut = Join-Path ([Environment]::GetFolderPath('Programs')) 'Theta.lnk'
$appEntry = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\{21B936DF-F5D5-47A5-A2D7-C24439BA3822}_is1'
if ((Test-Path $shortcut) -or (Test-Path $appEntry)) { throw 'Use a clean Windows runner for the installer test' }

function Invoke-Installer([string]$File, [string]$Arguments) {
    $run = Start-Process -FilePath $File -ArgumentList $Arguments -PassThru -Wait
    if ($run.ExitCode -ne 0) { throw "Installer exited with code $($run.ExitCode)" }
}

try {
    $flags = '/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP-'
    Invoke-Installer $exe "$flags /DIR=`"$target`""
    if (!(Test-Path "$target\theta.exe")) { throw 'Installed exe missing' }
    if (!(Test-Path $shortcut) -or !(Test-Path $appEntry)) { throw 'Start menu or Installed Apps entry missing' }
    if ($Launch) {
        # A successful install does not prove that the packaged executable can
        # load its dependencies and create a window. Use clean temp app state.
        $env:THETA_CONFIG_DIR = Join-Path $target 'smoke-config'
        $env:THETA_CACHE_DIR = Join-Path $target 'smoke-cache'
        $app = Start-Process -FilePath "$target\theta.exe" -ArgumentList '--demo' -PassThru
        try {
            $deadline = [DateTime]::UtcNow.AddSeconds(30)
            do {
                Start-Sleep -Milliseconds 250
                $app.Refresh()
                if ($app.HasExited) { throw "Installed Theta exited with code $($app.ExitCode)" }
                if ($app.MainWindowHandle -ne [IntPtr]::Zero -and $app.MainWindowTitle -match 'Theta') { break }
            } while ([DateTime]::UtcNow -lt $deadline)
            if ($app.MainWindowHandle -eq [IntPtr]::Zero -or $app.MainWindowTitle -notmatch 'Theta') {
                throw 'Installed Theta did not open its main window'
            }
            if (Test-Path "$env:THETA_CONFIG_DIR\logs\panic-*.log") { throw 'Installed Theta logged a startup panic' }
            Write-Host 'Installed Theta opened its main window'
        } finally {
            if (!$app.HasExited) { Stop-Process -Id $app.Id -Force; $app.WaitForExit() }
            Remove-Item Env:THETA_CONFIG_DIR, Env:THETA_CACHE_DIR
        }
    }
    # Reinstall into the same AppId and directory. Program data is not part of the installer.
    Invoke-Installer $exe "$flags /DIR=`"$target`""
    $uninstallers = @(Get-ChildItem -LiteralPath $target -Filter 'unins*.exe')
    if ($uninstallers.Count -ne 1) { throw 'Expected a single uninstall entry' }
    Invoke-Installer ($uninstallers[0].FullName) $flags
    if ((Test-Path "$target\theta.exe") -or (Test-Path $shortcut) -or (Test-Path $appEntry)) {
        throw 'Uninstall left an application file, shortcut, or registry entry behind'
    }
} finally {
    if (Test-Path $target) { Remove-Item -Recurse -Force -LiteralPath $target }
}
