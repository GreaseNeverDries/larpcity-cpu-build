# Puts this build over the LarpCity folder that AmericasLauncher installed, or takes it out again.
#
#   install.cmd                      finds the folder and installs
#   uninstall.cmd                    puts the launcher's own files back (the same as install.cmd -Restore)
#   install.cmd -Folder D:\CNF-Larp  installs into that folder
#   install.cmd -Yes                 does not stop to ask at a warning
#   install.cmd -Dlss D:\some\folder  takes NVIDIA's DLSS files from that folder (also: the dlss folder
#                                    beside install.cmd); each must carry NVIDIA's valid signature
#   install.cmd -KeepSettings        leaves the game's picture settings as they are
#
# It replaces these in the folder and keeps the launcher's own as *.stock beside them:
#   bin\larp.exe, bin\launch.ps1, bin\shader-replace\, BUILD.txt
# It copies NVIDIA's DLSS files it is given into bin\dlss (one there already is kept as *.stock), and
# turns on in data\7952987A\settings.ini: DLSS upscaling, DLSS frame generation 3x, Ray Reconstruction and
# DLSS 5 with the test PC's DLSS 5 tuning (the file before is kept as settings.ini.before-dlss5).
# Saves, the shader cache, options.ini and the FSR / Direct3D files are not touched.
param([string]$Folder, [switch]$Restore, [switch]$Yes, [string]$Dlss, [switch]$KeepSettings)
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

# The program is compiled for Intel's 6th generation and later (AMD Ryzen has the same instructions). Windows can say whether the processor
# has AVX2 (feature 40, PF_AVX2_INSTRUCTIONS_AVAILABLE): one without it cannot run this build at all.
function Test-Avx2 {
    try {
        $sig = '[DllImport("kernel32.dll")] public static extern bool IsProcessorFeaturePresent(uint feature);'
        $type = Add-Type -MemberDefinition $sig -Name 'Cpu' -Namespace 'LarpCpuBuild' -PassThru
        return $type::IsProcessorFeaturePresent(40)
    } catch { return $true }
}

# NVIDIA's DLSS files the build uses: upscaling, Ray Reconstruction, frame generation, DLSS 5. DLSS 5's is
# the one LarpCity pins: NVIDIA's official 310.9.16.0 (RTX 50), by its SHA-256.
$dlssFiles = [ordered]@{
    'nvngx_dlss.dll'   = 'DLSS upscaling'
    'nvngx_dlssd.dll'  = 'Ray Reconstruction'
    'nvngx_dlssg.dll'  = 'DLSS frame generation'
    'nvngx_dlssnr.dll' = 'DLSS 5'
}
$dlss5Sha256 = '2BC19BC09A7B89DD44F73E2AC0108FCC586E2154BDD0830F242F4F040E28789F'

# Whether a file is one of NVIDIA's: a valid Authenticode signature from NVIDIA, and for DLSS 5 the pinned digest.
function Test-NvidiaFile([string]$path, [string]$name) {
    $sig = Get-AuthenticodeSignature -LiteralPath $path
    if ($sig.Status -ne 'Valid' -or "$($sig.SignerCertificate.Subject)" -notmatch 'NVIDIA') { return $false }
    if ($name -eq 'nvngx_dlssnr.dll') { return (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash -eq $dlss5Sha256 }
    return $true
}

# The game's picture settings for this build, in the [picture] block of settings.ini (each key replaced or added).
$pictureSettings = [ordered]@{
    upscaler = 'dlss'; frame_generation = '3x'; frame_generator = 'dlss'; ray_reconstruction = 'on'
    dlss_nr = 'on'; dlss_nr_preset = 'auto'; dlss_nr_style = 'natural'; dlss_nr_passes = '1x'; dlss_nr_strength = '1.0'
    dlss_nr_intensity = '2.0'; dlss_nr_local_tone = '0.0'; dlss_nr_local_structure = '0.6'; dlss_nr_auto_mask = 'on'
    dlss_nr_skin_structure = '0.6'
}
function Set-PictureSettings([string]$file) {
    $lines = [System.Collections.Generic.List[string]]::new()
    if (Test-Path -LiteralPath $file) { foreach ($l in (Get-Content -LiteralPath $file)) { $lines.Add($l) } }
    $start = -1
    for ($i = 0; $i -lt $lines.Count; $i++) { if ($lines[$i].Trim() -ieq '[picture]') { $start = $i; break } }
    if ($start -lt 0) { $lines.Insert(0, '[picture]'); $start = 0 }
    $end = $lines.Count
    for ($i = $start + 1; $i -lt $lines.Count; $i++) { if ($lines[$i].Trim().StartsWith('[')) { $end = $i; break } }
    foreach ($k in $pictureSettings.Keys) {
        $line = "$k = $($pictureSettings[$k])"
        $at = -1
        for ($i = $start + 1; $i -lt $end; $i++) { if ($lines[$i] -match "^\s*$([regex]::Escape($k))\s*=") { $at = $i; break } }
        if ($at -ge 0) { $lines[$at] = $line } else { $lines.Insert($end, $line); $end++ }
    }
    New-Item -ItemType Directory -Force (Split-Path -Parent $file) | Out-Null
    [System.IO.File]::WriteAllLines($file, $lines, (New-Object System.Text.UTF8Encoding($false)))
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
            Stop-Plain 'NOTHING TO UNDO.' @('This build was not installed into this folder (there is no bin\larp.exe.stock).')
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
        Write-Host '  Your saves were not touched. The DLSS files and the picture settings stay as they are:'
        Write-Host '  the launcher''s version reads the same settings (DLSS 5 is not in it).'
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
    if ($cards.Count -gt 0 -and -not ($cards -match 'RTX 50[0-9]0')) {
        Confirm-Anyway @(
            'This build is made for an NVIDIA GeForce RTX 50 card (5060 to 5090).'
            "Graphics card found here: $($cards -join ', ')"
            'DLSS 5 needs one; on another card DLSS 5 stays off and frame generation 3x may not be offered.'
        )
    }

    # If the launcher has put a newer version of its own over an earlier install of this build, that
    # newer version is what uninstall should go back to: its BUILD.txt is not ours and its larp.exe is
    # neither this build's nor the kept one.
    $stockExe = Join-Path $bin 'larp.exe.stock'
    $note = Join-Path $Folder 'BUILD.txt'
    if ((Test-Path $stockExe) -and (Test-Path $note) -and ("$(Get-Content $note -TotalCount 1)" -notmatch '^LarpCity (CPU|DLSS 5) build')) {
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

    # NVIDIA's DLSS files: from -Dlss, else from the dlss folder beside install.cmd, if given.
    $dlssDir = Join-Path $bin 'dlss'
    New-Item -ItemType Directory -Force $dlssDir | Out-Null
    $from = if ($Dlss) { $Dlss.Trim().Trim('"') } else { Join-Path $pkg 'dlss' }
    if ($Dlss -and -not (Test-Path -LiteralPath $from)) { throw "There is no folder $from" }
    $refused = @()
    if (Test-Path -LiteralPath $from) {
        foreach ($name in $dlssFiles.Keys) {
            $found = Get-ChildItem -LiteralPath $from -Recurse -File -Filter $name -ErrorAction SilentlyContinue |
                Where-Object { $_.Name -ieq $name }
            if (-not $found) { continue }
            $good = $found | Where-Object { Test-NvidiaFile $_.FullName $name } | Select-Object -First 1
            if (-not $good) { $refused += $name; continue }
            $dest = Join-Path $dlssDir $name
            if (Test-Path -LiteralPath $dest) {
                if ((Get-FileHash -LiteralPath $dest).Hash -eq (Get-FileHash -LiteralPath $good.FullName).Hash) { continue }
                if (-not (Test-Path -LiteralPath "$dest.stock")) { Copy-Item -LiteralPath $dest -Destination "$dest.stock" }
            }
            Copy-Item -LiteralPath $good.FullName -Destination $dest -Force
            Unblock-File -LiteralPath $dest
            Write-Host "  copied $name ($($dlssFiles[$name]))"
        }
    }
    $lacking = @($dlssFiles.Keys | Where-Object {
        $f = Join-Path $dlssDir $_
        -not ((Test-Path -LiteralPath $f) -and (Test-NvidiaFile $f $_))
    })

    # The picture settings.
    $settings = Join-Path $Folder 'data\7952987A\settings.ini'
    if (-not $KeepSettings) {
        if ((Test-Path -LiteralPath $settings) -and -not (Test-Path -LiteralPath "$settings.before-dlss5")) {
            Copy-Item -LiteralPath $settings -Destination "$settings.before-dlss5"
        }
        Set-PictureSettings $settings
    }

    Write-Host ''
    Write-Host '  DONE. The DLSS 5 build is installed.' -ForegroundColor Green
    Write-Host "  (larp.exe $($have.Substring(0, 8).ToLower()), $((Get-ChildItem $shaders -File).Count) shader files)"
    if (-not $KeepSettings) {
        Write-Host '  Picture settings: DLSS, frame generation 3x, Ray Reconstruction and DLSS 5 are on (F10 in the game changes them).'
    }
    Write-Host ''
    if ($refused.Count -gt 0) {
        Write-Host "  NOT COPIED, not NVIDIA's signed file (or not the DLSS 5 file LarpCity accepts): $($refused -join ', ')" -ForegroundColor Yellow
        Write-Host ''
    }
    if ($lacking.Count -gt 0) {
        Write-Host '  STILL MISSING in bin\dlss:' -ForegroundColor Yellow
        foreach ($name in $lacking) { Write-Host "    $name  ($($dlssFiles[$name]): off without it)" }
        Write-Host '  Put NVIDIA''s files in the dlss folder next to install.cmd and double-click install.cmd again.'
        Write-Host '  READ ME FIRST.txt says which files and where they come from.'
        Write-Host ''
    }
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
