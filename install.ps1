# Installs Evertpad on Windows and adds it to the Start menu.
$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot

cargo install --path . --locked
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$folder = if ($env:CARGO_INSTALL_ROOT) { $env:CARGO_INSTALL_ROOT }
    elseif ($env:CARGO_HOME) { $env:CARGO_HOME }
    else { Join-Path $env:USERPROFILE ".cargo" }
$program = Join-Path $folder "bin\evertpad.exe"
$menu = [Environment]::GetFolderPath("Programs")
$shortcut = (New-Object -ComObject WScript.Shell).CreateShortcut((Join-Path $menu "Evertpad.lnk"))
$shortcut.TargetPath = $program
$shortcut.WorkingDirectory = $env:USERPROFILE
$shortcut.Save()
Write-Host "Done. Evertpad is in the Start menu."
