# Puts this build over the LarpCity folder that AmericasLauncher installed, or takes it out again.
#
#   install.cmd                      finds the folder and installs
#   uninstall.cmd                    puts the launcher's own files back (the same as install.cmd -Restore)
#   install.cmd -Folder D:\CNF-Larp  installs into that folder
#   install.cmd -Yes                 does not stop to ask at a warning
#
# It replaces these in the folder and keeps the launcher's own as *.stock beside them:
#   bin\larp.exe, bin\launch.ps1, bin\shader-replace\, BUILD.txt
# Saves, settings, the shader cache, options.ini and the DLSS / FSR / Direct3D files are not touched.
param([string]$Folder, [switch]$Restore, [switch]$Yes)
$ErrorActionPreference = 'Stop'
$pkg = $PSScriptRoot

function Stop-Plain([string]$title, [string[]]$lines) {
    Write-Host ''
    Write-Host "  $title" -ForegroundColor Yellow
    Write-Host ''
    foreach ($line in $lines) { Write-Host "  $line" }
    Write-Host ''
    exit 1
}

function Confirm-Anyway([string[]]$lines) {
    Write-Host ''
    Write-Host '  PLEASE READ' -ForegroundColor Yellow
    Write-Host ''
    foreach ($line in $lines) { Write-Host "  $line" }
    Write-Host ''
    if ($Yes) { return }
    $answer = ''
    try { $answer = Read-Host '  Type YES and press Enter to install anyway. Just press Enter to stop' } catch { }
    if ("$answer".Trim() -ne 'YES') { Stop-Plain 'STOPPED. Nothing was changed.' @() }
}

function Test-Larp([string]$dir) {
    $dir -and (Test-Path (Join-Path $dir 'bin\larp.exe')) -and
        ((Test-Path (Join-Path $dir 'series-x.cmd')) -or (Test-Path (Join-Path $dir 'series-s.cmd')))
}

# A folder moved with the launcher's gear menu is named in the launcher's settings.
function Get-LauncherFolder([string]$setting) {
    $config = Join-Path $env:LOCALAPPDATA 'AmericasLauncher\config.json'
    if (-not (Test-Path $config)) { return '' }
    try {
        $value = (Get-Content $config -Raw | ConvertFrom-Json).$setting
        if ($value) { return [string]$value }
    } catch { }
    return ''
}

function Find-Larp([string]$setting, [string]$defaultName) {
    foreach ($dir in (Get-LauncherFolder $setting), (Join-Path $env:LOCALAPPDATA $defaultName)) {
        if (Test-Larp $dir) { return $dir }
    }
    return ''
}

# The program is compiled for Intel's 6th generation and later. Windows can say whether the processor
# has AVX2 (feature 40, PF_AVX2_INSTRUCTIONS_AVAILABLE): one without it cannot run this build at all.
function Test-Avx2 {
    try {
        $sig = '[DllImport("kernel32.dll")] public static extern bool IsProcessorFeaturePresent(uint feature);'
        $type = Add-Type -MemberDefinition $sig -Name 'Cpu' -Namespace 'LarpCpuBuild' -PassThru
        return $type::IsProcessorFeaturePresent(40)
    } catch { return $true }
}

try {
    if (-not $Folder) {
        $Folder = Find-Larp 'CnfCommunityFolder' 'CNF-Larp-Community'
        if (-not $Folder) {
            $other = @()
            if (Find-Larp 'CnfFolder' 'CNF-Larp') { $other += 'Original CNF' }
            if (Find-Larp 'CnfAmdFolder' 'CNF-Larp-AMD') { $other += 'Larp-AMD' }
            $lines = @(
                'I could not find LarpCity on this PC.'
                ''
                'Do this first, then double-click install.cmd again:'
                '  1. Open AmericasLauncher.'
                '  2. On the left choose Launch, then CNF.'
                '  3. Click the card "Larpcity (Community)".'
                '  4. Click Install, then "Install last", and wait until it has finished.'
            )
            if ($other.Count -gt 0) {
                $lines += ''
                $lines += "(I did find $($other -join ' and '), but this build only goes over Larpcity (Community).)"
            }
            Stop-Plain 'NOT INSTALLED. Nothing was changed.' $lines
        }
    }
    $Folder = $Folder.Trim().Trim('"')
    if (-not (Test-Path $Folder)) { Stop-Plain 'NOT INSTALLED. Nothing was changed.' @("There is no folder $Folder") }
    $Folder = (Resolve-Path $Folder).Path
    if (-not (Test-Larp $Folder)) {
        Stop-Plain 'NOT INSTALLED. Nothing was changed.' @(
            "$Folder does not look like a LarpCity folder:"
            'it has no bin\larp.exe together with series-x.cmd or series-s.cmd.'
        )
    }
    if (Get-Process larp -ErrorAction SilentlyContinue) {
        Stop-Plain 'NOT INSTALLED. Nothing was changed.' @(
            'The game is running.'
            'Close the game, then double-click this file again.'
        )
    }
    $bin = Join-Path $Folder 'bin'
    Write-Host ''
    Write-Host "  LarpCity folder: $Folder"

    $files = 'bin\larp.exe', 'bin\launch.ps1', 'BUILD.txt'
    $shaders = Join-Path $bin 'shader-replace'

    if ($Restore) {
        if (-not (Test-Path (Join-Path $Folder 'bin\larp.exe.stock'))) {
            Stop-Plain 'NOTHING TO UNDO.' @('The CPU build was not installed into this folder (there is no bin\larp.exe.stock).')
        }
        foreach ($f in $files) {
            $stock = Join-Path $Folder "$f.stock"
            if (Test-Path $stock) { Copy-Item -LiteralPath $stock -Destination (Join-Path $Folder $f) -Force }
        }
        if (Test-Path "$shaders.stock") {
            if (Test-Path $shaders) { Remove-Item -LiteralPath $shaders -Recurse -Force }
            Copy-Item -LiteralPath "$shaders.stock" -Destination $shaders -Recurse
        }
        Write-Host ''
        Write-Host '  DONE. The launcher''s own LarpCity is back.' -ForegroundColor Green
        Write-Host ''
        Write-Host '  Your saves and settings were not touched.'
        Write-Host ''
        exit 0
    }

    $missing = @('bin\larp.exe', 'bin\launch.ps1', 'bin\shader-replace', 'BUILD.txt' | Where-Object { -not (Test-Path (Join-Path $pkg $_)) })
    if ($missing.Count -gt 0) {
        Stop-Plain 'NOT INSTALLED. Nothing was changed.' @(
            "Files are missing next to install.cmd: $($missing -join ', ')"
            ''
            'Right-click the zip file you downloaded, choose "Extract All...",'
            'then open the new folder and double-click install.cmd there.'
        )
    }

    if (-not (Test-Avx2)) {
        Confirm-Anyway @(
            'Windows says this processor does not have AVX2.'
            'This build needs an Intel processor of the 6th generation (2015) or later, or an AMD Ryzen.'
            'On an older processor the game will not start with it.'
        )
    }
    $cards = @(Get-CimInstance Win32_VideoController -ErrorAction SilentlyContinue | ForEach-Object { $_.Name })
    $stockNote = Join-Path $Folder 'BUILD.txt.stock'
    if (-not (Test-Path $stockNote)) { $stockNote = Join-Path $Folder 'BUILD.txt' }
    $amdBuild = (Test-Path $stockNote) -and ("$(Get-Content $stockNote -TotalCount 1)" -match 'AMD')
    if (($cards.Count -gt 0 -and -not ($cards -match 'NVIDIA')) -or $amdBuild) {
        Confirm-Anyway @(
            'This build is made for NVIDIA graphics cards and was only tested on one.'
            "Graphics card found here: $($cards -join ', ')"
            'LarpCity has its own version for AMD cards, and this build does not have that work in it.'
            'It may run worse here, or not at all. uninstall.cmd puts everything back.'
        )
    }

    # If the launcher has put a newer version of its own over an earlier install of this build, that
    # newer version is what uninstall should go back to: its BUILD.txt is not ours and its larp.exe is
    # neither this build's nor the kept one.
    $stockExe = Join-Path $bin 'larp.exe.stock'
    $note = Join-Path $Folder 'BUILD.txt'
    if ((Test-Path $stockExe) -and (Test-Path $note) -and ("$(Get-Content $note -TotalCount 1)" -notlike 'LarpCity CPU build*')) {
        $nowHash = (Get-FileHash (Join-Path $bin 'larp.exe') -Algorithm SHA256).Hash
        if ($nowHash -ne (Get-FileHash $stockExe -Algorithm SHA256).Hash -and
            $nowHash -ne (Get-FileHash (Join-Path $pkg 'bin\larp.exe') -Algorithm SHA256).Hash) {
            foreach ($f in $files) {
                $now = Join-Path $Folder $f
                if (Test-Path $now) { Copy-Item -LiteralPath $now -Destination "$now.stock" -Force }
            }
            if (Test-Path "$shaders.stock") { Remove-Item -LiteralPath "$shaders.stock" -Recurse -Force }
            Write-Host '  The launcher had put a newer version of its own here: uninstall.cmd will go back to that one.'
        }
    }

    # The launcher's own files are kept once, and never written over by a later install.
    foreach ($f in $files) {
        $now = Join-Path $Folder $f
        $stock = "$now.stock"
        if ((Test-Path $now) -and -not (Test-Path $stock)) { Copy-Item -LiteralPath $now -Destination $stock }
    }
    if ((Test-Path $shaders) -and -not (Test-Path "$shaders.stock")) {
        Copy-Item -LiteralPath $shaders -Destination "$shaders.stock" -Recurse
    }

    foreach ($f in $files) { Copy-Item -LiteralPath (Join-Path $pkg $f) -Destination (Join-Path $Folder $f) -Force }
    if (Test-Path $shaders) { Remove-Item -LiteralPath $shaders -Recurse -Force }
    Copy-Item -LiteralPath (Join-Path $pkg 'bin\shader-replace') -Destination $shaders -Recurse
    Get-ChildItem -LiteralPath $bin -Recurse -File | Unblock-File

    $want = (Get-FileHash (Join-Path $pkg 'bin\larp.exe') -Algorithm SHA256).Hash
    $have = (Get-FileHash (Join-Path $bin 'larp.exe') -Algorithm SHA256).Hash
    if ($want -ne $have) { throw 'bin\larp.exe did not copy whole' }

    Write-Host ''
    Write-Host '  DONE. The CPU build is installed.' -ForegroundColor Green
    Write-Host "  (larp.exe $($have.Substring(0, 8).ToLower()), $((Get-ChildItem $shaders -File).Count) shader files)"
    Write-Host ''
    Write-Host '  What to do now:'
    Write-Host '    1. Open AmericasLauncher. On the left choose Launch, then CNF,'
    Write-Host '       then the card "Larpcity (Community)".'
    Write-Host '    2. Click Play Series X (graphics card with 16 GB or more) or Play Series S.'
    Write-Host '    3. The first start is slow. A counter at the top of the game window goes up to 100 %.'
    Write-Host '       The game does not react to anything until then. Leave it alone and wait.'
    Write-Host '    4. When the screen turns grey, press Start or A on the controller (or Enter).'
    Write-Host ''
    Write-Host '  Remember: do not click Install or Update for Larpcity (Community) in the launcher any more.' -ForegroundColor Yellow
    Write-Host '  That puts the launcher''s own version back. If it happened, double-click install.cmd again.'
    Write-Host ''
    exit 0
} catch {
    Write-Host ''
    Write-Host '  SOMETHING WENT WRONG.' -ForegroundColor Red
    Write-Host ''
    Write-Host "  $($_.Exception.Message)"
    Write-Host ''
    Write-Host '  Close the game and the launcher and double-click install.cmd again.'
    Write-Host '  To go back to the launcher''s own version, double-click uninstall.cmd.'
    Write-Host ''
    exit 1
}
