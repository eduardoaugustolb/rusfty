param([string]$Binary = (Join-Path $PSScriptRoot 'rusfty.exe'))
$ErrorActionPreference = 'Stop'
$source = Get-Item -LiteralPath $Binary
if ($source.PSIsContainer) { throw "Informe o executável portátil." }
$icon = Join-Path $PSScriptRoot 'rusfty.ico'
if (!(Test-Path -LiteralPath $icon -PathType Leaf)) {
    $icon = Join-Path $PSScriptRoot '../assets/rusfty.ico'
}
$icon = (Get-Item -LiteralPath $icon).FullName
$destination = Join-Path ([Environment]::GetFolderPath('LocalApplicationData')) 'Rusfty'
[void][IO.Directory]::CreateDirectory($destination)
$target = Join-Path $destination 'rusfty.exe'
$temp = Join-Path $destination ([IO.Path]::GetRandomFileName())
try {
    [IO.File]::Copy($source.FullName, $temp)
    if ([IO.File]::Exists($target)) {
        [IO.File]::Replace($temp, $target, [NullString]::Value)
    } else {
        [IO.File]::Move($temp, $target)
    }
} finally {
    [IO.File]::Delete($temp)
}
$installedIcon = Join-Path $destination 'rusfty.ico'
[IO.File]::Copy($icon, $installedIcon, $true)
$shell = New-Object -ComObject WScript.Shell
foreach ($folder in @('DesktopDirectory', 'Programs')) {
    $path = [Environment]::GetFolderPath($folder)
    if (!$path) { continue }
    $link = Join-Path $path 'Rusfty.lnk'
    if (Test-Path -LiteralPath $link) { continue }
    $shortcut = $shell.CreateShortcut($link)
    $shortcut.TargetPath = $target
    $shortcut.WorkingDirectory = $destination
    $shortcut.IconLocation = "$installedIcon,0"
    $shortcut.Save()
}
