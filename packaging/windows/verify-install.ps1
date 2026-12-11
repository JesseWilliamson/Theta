param(
    [Parameter(Mandatory = $true)][string]$Setup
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
