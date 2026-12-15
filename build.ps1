# Builds larp.exe the way the release was built and makes the install package in dist\.
#
#   .\build.ps1              build + package (about 7 minutes on an 8-core processor)
#   .\build.ps1 -NoProfile   without the play-session profile in pgo\merged.profdata
#   .\build.ps1 -Cpu native  for the processor of this PC only (default: skylake = Intel 6th gen and later, AMD Ryzen)
#   .\build.ps1 -PackageOnly  makes the package again from the program already built (no cargo)
#
# NVIDIA's DLSS files put in package\dlss (git ignores them there) go into the package's dlss folder.
#
# Needs Git, Visual Studio Build Tools with the C++ workload, and rustup; the Rust version named in
# rust-toolchain.toml is installed by rustup at the first build. Close the game before building.
param([switch]$NoProfile, [string]$Cpu = 'skylake', [switch]$PackageOnly)
$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot
if (Get-Process larp -ErrorAction SilentlyContinue) { throw 'The game is running: close it before building.' }

# Flags are passed with a separator that paths with spaces survive.
$flags = @('-C', "target-cpu=$Cpu")
$profile_ = Join-Path $root 'pgo\merged.profdata'
$guided = -not $NoProfile -and (Test-Path $profile_)
if ($guided) { $flags += @('-C', "profile-use=$profile_") }
# The program names source files in its error messages: the folders of Rust's package cache and
# toolchain are in the user's own folder, and that name stays out of the program.
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
$rustupHome = if ($env:RUSTUP_HOME) { $env:RUSTUP_HOME } else { Join-Path $env:USERPROFILE '.rustup' }
$flags += @("--remap-path-prefix=$cargoHome=cargo", "--remap-path-prefix=$rustupHome=rustup")
$env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]0x1f
# The bundled C code (opus, built by the cc crate with MSVC) names its source files in asserts: /d1trimfile cuts
# this folder off those names, so no path of the building PC is in the program.
$env:CFLAGS = "/d1trimfile:$root\"
Remove-Item env:RUSTFLAGS -ErrorAction SilentlyContinue
$env:CARGO_PROFILE_RELEASE_LTO = 'fat'
$env:CARGO_PROFILE_RELEASE_CODEGEN_UNITS = '1'

if (-not $PackageOnly) {
    Push-Location $root
    try {
        cargo build --release --locked -p larp
        if ($LASTEXITCODE -ne 0) { throw "cargo build failed ($LASTEXITCODE)" }
    } finally { Pop-Location }
}

$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root 'target' }
$exe = Join-Path $target 'release\larp.exe'
$shaders = Join-Path $target 'shader-replace'
if (-not (Test-Path $exe)) { throw "no $exe" }
if (-not (Test-Path $shaders)) { throw "no $shaders (the build makes it)" }
$hash = (Get-FileHash $exe -Algorithm SHA256).Hash.ToLower()

$name = "larpcity-dlss5-$($hash.Substring(0, 8))"
$dist = Join-Path $root 'dist'
$stage = Join-Path $dist $name
if (Test-Path $stage) { Remove-Item -LiteralPath $stage -Recurse -Force }
New-Item -ItemType Directory -Force (Join-Path $stage 'bin') | Out-Null
Copy-Item (Join-Path $root 'package\install.cmd'), (Join-Path $root 'package\uninstall.cmd'), (Join-Path $root 'package\install.ps1'),
    (Join-Path $root 'package\READ ME FIRST.txt') $stage
Copy-Item (Join-Path $root 'package\bin\launch.ps1') (Join-Path $stage 'bin')
# The dlss folder: NVIDIA's DLSS files (install.ps1 copies them into the game's bin\dlss) and a note on them.
Copy-Item (Join-Path $root 'package\dlss') (Join-Path $stage 'dlss') -Recurse
Copy-Item $exe (Join-Path $stage 'bin')
Copy-Item $shaders (Join-Path $stage 'bin\shader-replace') -Recurse
Copy-Item (Join-Path $root 'LICENSE') (Join-Path $stage 'LICENSE.txt')
Copy-Item (Join-Path $root 'README.md'), (Join-Path $root 'CHANGES.md') $stage
$base = (Get-Content (Join-Path $root 'UPSTREAM.txt') -TotalCount 1).Trim()
@(
    "LarpCity DLSS 5 build for RTX 50 cards ($base + CPU work + DLSS 5, frame generation pacing, Ray Reconstruction; target-cpu=$Cpu, fat LTO$(if ($guided) { ', profile-guided' }))"
    "larp.exe sha256: $hash"
    "built $(Get-Date -Format 'yyyy-MM-dd HH:mm'); source and notes: README.md, CHANGES.md"
) | Set-Content -Encoding utf8 (Join-Path $stage 'BUILD.txt')
$zip = Join-Path $dist "$name.zip"
if (Test-Path $zip) { Remove-Item -LiteralPath $zip -Force }
Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $zip
Write-Host "built:   $exe"
Write-Host "sha256:  $hash"
Write-Host "package: $zip ($([math]::Round((Get-Item $zip).Length / 1MB, 1)) MB)"
