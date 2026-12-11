# Puts this build over a CNF-Larp (LarpCity) folder that AmericasLauncher installed, or takes it out again.
#
#   install.cmd                      finds the folder and installs
#   install.cmd -Folder D:\CNF-Larp  installs into that folder
#   install.cmd -Restore             puts the launcher's own files back
#
# It replaces three things in the folder and keeps the launcher's own as *.stock beside them:
#   bin\larp.exe, bin\launch.ps1, bin\shader-replace\
# Saves, settings, the shader cache, options.ini and the DLSS / FSR / Direct3D files are not touched.
param([string]$Folder, [switch]$Restore)
$ErrorActionPreference = 'Stop'
$pkg = $PSScriptRoot

function Test-Larp([string]$dir) {
    $dir -and (Test-Path (Join-Path $dir 'bin\larp.exe')) -and
        ((Test-Path (Join-Path $dir 'series-x.cmd')) -or (Test-Path (Join-Path $dir 'series-s.cmd')))
}

if (-not $Folder) {
    $found = @()
    # A folder moved with the launcher's gear menu is named in its settings.
    $config = Join-Path $env:LOCALAPPDATA 'AmericasLauncher\config.json'
    if (Test-Path $config) {
        try {
            $moved = (Get-Content $config -Raw | ConvertFrom-Json).CnfFolder
            if (Test-Larp $moved) { $found += $moved }
        } catch { }
    }
    foreach ($name in 'CNF-Larp-Community', 'CNF-Larp') {
        $dir = Join-Path $env:LOCALAPPDATA $name
        if ((Test-Larp $dir) -and $found -notcontains $dir) { $found += $dir }
    }
    if ($found.Count -eq 0) {
        throw 'No CNF-Larp folder found. Install CNF-Larp in AmericasLauncher first, or name the folder: install.cmd -Folder <folder with series-x.cmd>'
    }
    if ($found.Count -eq 1) { $Folder = $found[0] }
    else {
        for ($i = 0; $i -lt $found.Count; $i++) { Write-Host "  $($i + 1). $($found[$i])" }
        $pick = Read-Host "Which folder (1-$($found.Count))"
        $Folder = $found[[int]$pick - 1]
    }
}
$Folder = (Resolve-Path $Folder.Trim().Trim('"')).Path
if (-not (Test-Larp $Folder)) { throw "$Folder does not look like CNF-Larp: no bin\larp.exe with series-x.cmd or series-s.cmd" }
if (Get-Process larp -ErrorAction SilentlyContinue) { throw 'The game is running: close it first.' }
$bin = Join-Path $Folder 'bin'
Write-Host "folder: $Folder"

$files = 'bin\larp.exe', 'bin\launch.ps1', 'BUILD.txt'
$shaders = Join-Path $bin 'shader-replace'

if ($Restore) {
    foreach ($f in $files) {
        $stock = Join-Path $Folder "$f.stock"
        if (Test-Path $stock) { Copy-Item -LiteralPath $stock -Destination (Join-Path $Folder $f) -Force; Write-Host "put back: $f" }
    }
    if (Test-Path "$shaders.stock") {
        if (Test-Path $shaders) { Remove-Item -LiteralPath $shaders -Recurse -Force }
        Copy-Item -LiteralPath "$shaders.stock" -Destination $shaders -Recurse
        Write-Host 'put back: bin\shader-replace'
    }
    Write-Host 'The launcher''s own files are back. The *.stock copies stay where they are.'
    exit 0
}

foreach ($need in 'bin\larp.exe', 'bin\launch.ps1', 'bin\shader-replace', 'BUILD.txt') {
    if (-not (Test-Path (Join-Path $pkg $need))) { throw "this package is incomplete: no $need beside install.ps1" }
}
# The launcher's own files are kept once, and never written over by a later install.
foreach ($f in $files) {
    $now = Join-Path $Folder $f
    $stock = "$now.stock"
    if ((Test-Path $now) -and -not (Test-Path $stock)) { Copy-Item -LiteralPath $now -Destination $stock; Write-Host "kept: $f.stock" }
}
if ((Test-Path $shaders) -and -not (Test-Path "$shaders.stock")) {
    Copy-Item -LiteralPath $shaders -Destination "$shaders.stock" -Recurse
    Write-Host 'kept: bin\shader-replace.stock'
}

foreach ($f in $files) { Copy-Item -LiteralPath (Join-Path $pkg $f) -Destination (Join-Path $Folder $f) -Force }
if (Test-Path $shaders) { Remove-Item -LiteralPath $shaders -Recurse -Force }
Copy-Item -LiteralPath (Join-Path $pkg 'bin\shader-replace') -Destination $shaders -Recurse
Get-ChildItem -LiteralPath $bin -Recurse -File | Unblock-File

$want = (Get-FileHash (Join-Path $pkg 'bin\larp.exe') -Algorithm SHA256).Hash
$have = (Get-FileHash (Join-Path $bin 'larp.exe') -Algorithm SHA256).Hash
if ($want -ne $have) { throw 'bin\larp.exe did not copy whole: run install.cmd again' }
Write-Host "installed: larp.exe $($have.Substring(0, 8).ToLower()), $((Get-ChildItem $shaders -File).Count) shader files"
Write-Host 'Now press Play Series X (or S) in AmericasLauncher. The first start makes its shaders again: wait for it.'
Write-Host 'Do not use Install or Update for CNF-Larp in the launcher afterwards: it puts its own larp.exe back. If it did, run install.cmd again.'
