# Starts the game with the program in this folder, in its window, and waits for it to end. Started by
# series-x.cmd (the game sees an Xbox Series X) and series-s.cmd (which passes -SeriesS); both hand on
# -Intro, which keeps the game's intro video.
#
# The game's folder is read from game-dir.txt (configure.cmd or AmericasLauncher writes it), the
# frame-rate cap and the stream budget from options.ini, both in the package's folder, at each launch.
# The shader cache, the game's saves and settings, and the log stay there too: cache\, data\,
# logs\play.log (written anew at each launch).
#
# This is the launcher of the DLSS 5 build (see README.md of the repository): the stock launcher plus the
# switches under "CPU BUILD" and "DLSS 5, FRAME GENERATION" below. To change one without editing this file, put `LARP_NAME=value` lines
# in user.env beside options.ini; they are set last.
param([switch]$Intro, [switch]$SeriesS)
$ErrorActionPreference = 'Stop'
$bin = $PSScriptRoot
$here = Split-Path -Parent $bin

$gameFile = Join-Path $here 'game-dir.txt'
if (-not (Test-Path $gameFile)) { throw 'no game-dir.txt: run configure.cmd first' }
$gameDir = (Get-Content $gameFile -TotalCount 1).Trim()
$title = Join-Path $gameDir 'game_scarlett_master.exe'
if (-not (Test-Path $title)) { throw "no game at ${title}: run configure.cmd again" }

# options.ini: `key = value` lines, `;` starts a comment. A key left out keeps the value below.
$ini = Join-Path $here 'options.ini'
$opt = @{ frame_rate = '60'; stream_budget = 'default' }
if (Test-Path $ini) {
    foreach ($line in Get-Content $ini) {
        $t = ($line -replace '[;#].*$', '').Trim()
        if (-not $t) { continue }
        $k, $v = $t -split '=', 2 | ForEach-Object { $_.Trim().ToLowerInvariant() }
        if ($null -eq $v) { throw "${ini}: not a `key = value` line: $line" }
        # A key of a newer package's options.ini that this launcher does not know is left alone.
        if (-not $opt.ContainsKey($k)) { Write-Host "options.ini: '$k' is not used by this launcher"; continue }
        $opt[$k] = $v
    }
}
if ($opt['frame_rate'] -notin '30', '40', '60') {
    throw "${ini}: frame_rate is 30, 40 or 60, not $($opt['frame_rate'])"
}
if ($opt['stream_budget'] -notmatch '^(default|[1-9][0-9]{0,6})$') {
    throw "${ini}: stream_budget is default or a number of MB (as 2000), not $($opt['stream_budget'])"
}

if (Get-Process larp -ErrorAction SilentlyContinue) { throw 'the game is already running: close it first' }

# Only these switches: none taken over from the shell this is started in.
Get-ChildItem env:LARP_* | ForEach-Object { Remove-Item "env:$($_.Name)" }
$env:LARP_CACHE_DIR = Join-Path $here 'cache'
$env:LARP_DATA_DIR = Join-Path $here 'data'
$env:LARP_FRAME_RATE = $opt['frame_rate']
$env:LARP_DLSS_PATH = Join-Path $bin 'dlss'
$env:LARP_FSR_PATH = Join-Path $bin 'fsr'
$env:LARP_DS_TRIGGERS = '1'
$env:LARP_PROMPTS = 'auto'
$env:LARP_TRAINER = '1'
$env:LARP_DISPLAY_MODE = 'borderless'

# ---- CPU BUILD -------------------------------------------------------------------------------------
# Each line names the switch that turns its part off again. Measured on one PC (i9-9900K, RTX 5070 Ti,
# 32 GB, Series X, 2560x1440); see README.md for the numbers.
#
# Batched executes, libdeflate for the game's archives, lean heap lookups and copies, in-place reads
# (ported from Bandaid). The command-list deferral of that port stays off: it made frame times uneven.
$env:LARP_DEFER = '0'; $env:LARP_REPLAY = '0'; $env:LARP_EXEC_HELP = '0'; $env:LARP_EXEC_BATCH = '1'
$env:LARP_INFLATE = 'libdeflate'; $env:LARP_HEAP_LOOKS = 'lean'; $env:LARP_HEAP_COPY_COMPACT = '1'; $env:LARP_INPLACE = '1'
# The game's clzero zeroing loops (an AMD instruction an Intel processor lacks) run as native code
# instead of tens of thousands of emulated exceptions a second. A processor that has clzero is left as
# it is. Off: LARP_ZERO_NATIVE=0.
$env:LARP_ZERO_NATIVE = '1'
# The once-a-frame pass over the view heap runs on a thread of the layer's, not inside one of the game's
# recording threads. Off: LARP_HEAP_AHEAD=0.
$env:LARP_HEAP_AHEAD = '1'
# Host copies of small game buffers without a system call: cut from standing heaps, made once, made
# ahead on a worker. Costs about 60 MB of PC memory and 320 MB of card memory.
# Off: LARP_COPY_SLABS=0, LARP_ONE_MAKER=0, LARP_BUFFER_AHEAD=0.
$env:LARP_COPY_SLABS = '1'; $env:LARP_ONE_MAKER = '1'; $env:LARP_BUFFER_AHEAD = '1'
# Audio off the game's busiest worker threads and at "Pro Audio" priority; libopus decodes.
# Off: LARP_OPUS= , LARP_APU_AHEAD=0, LARP_DSP_AHEAD=0, LARP_AUDIO_HELPER= , LARP_XMA_PRIORITY=1.
$env:LARP_OPUS = 'lib'; $env:LARP_APU_AHEAD = '1'; $env:LARP_DSP_AHEAD = '1'; $env:LARP_AUDIO_HELPER = 'fast'
$env:LARP_XMA_PRIORITY = '2'
# ---- DLSS 5, FRAME GENERATION, RAY RECONSTRUCTION, HDR (needs an RTX 50 card; see READ ME FIRST.txt) ----
# DLSS 5 (neural rendering) on at every start, whatever the F10 row says; F10 or F11 still turn it off for
# the session. It needs NVIDIA's nvngx_dlssnr.dll in bin\dlss (not in this package: install.cmd -Dlss).
# Off: LARP_DLSS5_START= .
$env:LARP_DLSS5_START = 'on'
# HDR10 output when Windows HDR is on (with it off the game stays SDR), and DLSS 5's HDR bridge: DLSS 5
# sees a tone-mapped copy and only its change is brought back, so HDR highlights keep their range.
# Off: LARP_HDR=0, LARP_DLSS_NR_HDR=0.
$env:LARP_HDR = '1'; $env:LARP_DLSS_NR_HDR = '1'; $env:LARP_DLSS_NR_HDR_CURVE = 'maxrgb'
# Frame generation's pacing: Presents on the swap chain's own queue, each picture shown at its content's
# time plus one delay (not the moment it is made). Frame generation itself is the F10 row (install.cmd sets
# DLSS 3x). Off: LARP_PRESENT_QUEUE= , LARP_FG_PACE= , LARP_FG_GRID= .
$env:LARP_PRESENT_QUEUE = 'own'; $env:LARP_FG_PACE = 'steady,trail,follow'; $env:LARP_FG_GRID = 'true'
# With frame generation off, each frame is shown at its title's present plus one delay once the card has
# made it, as a console shows frames on the display's beat, instead of the moment the card finishes it
# (frames 5+ ms off the one before 26 % -> 8 % on the test PC, no frame-rate cost). Off: LARP_EVEN_SHOW=0.
$env:LARP_EVEN_SHOW = '1'
# The graphics driver's background compile threads are held on the last 4 logical CPUs during play, and
# get every CPU again while a draw waits for a pipeline or a frame runs long. Only with 12 or more
# logical CPUs. Off: LARP_D3D_BACKGROUND_CPUS=0.
if ([Environment]::ProcessorCount -ge 12) { $env:LARP_D3D_BACKGROUND_CPUS = '4' }
# A streamed texture's host texture is made on the storage worker, not inside the submission.
# Off: LARP_TEX_AHEAD=0.
$env:LARP_TEX_AHEAD = '1'
# The title's recording threads at a raised Windows priority (upstream #6004). On the test PC 3.6 ms a frame
# faster, in 58 of 61 back-to-back pairs. Off: LARP_OPT_RECORD_PRIORITY=0.
$env:LARP_OPT_RECORD_PRIORITY = '1'
# Pipelines drawn in earlier runs stay made until Windows' memory headroom is under 512 MB (built in: 4 GB).
# Fewer pipelines made in play on a PC near its memory limit. Off: LARP_KEEP_DRAWN_FLOOR_MB= .
$env:LARP_KEEP_DRAWN_FLOOR_MB = '512'
# The shader optimiser's two opt-in passes (the title's compute passes 14.3 -> 11.5 ms a frame on the test PC).
# Part of the shader cache's key: changing it means one long shader warm-up. Off: LARP_SHADER_OPT=127.
$env:LARP_SHADER_OPT = '767'
# ---- end of CPU BUILD ------------------------------------------------------------------------------

# user.env beside options.ini: `LARP_NAME=value` lines, `;` or `#` starts a comment. Set over everything
# above, for example LARP_HDR=0 (no HDR10 even with Windows HDR on) or LARP_TEX_AHEAD=0.
$userEnv = Join-Path $here 'user.env'
if (Test-Path $userEnv) {
    foreach ($line in Get-Content $userEnv) {
        $t = ($line -replace '^\s*[;#].*$', '').Trim()
        if (-not $t) { continue }
        $n, $v = $t -split '=', 2 | ForEach-Object { $_.Trim() }
        if ($n -notmatch '^LARP_[A-Z0-9_]+$' -or $null -eq $v) { throw "${userEnv}: not a LARP_NAME=value line: $line" }
        Set-Item "env:$n" $v
        Write-Host "user.env: $n=$v"
    }
}
# RUNNER_EXTRA (test starts): `LARP_NAME=value` pairs separated by `;`, set last. Unset in a normal start.
if ($env:RUNNER_EXTRA) {
    foreach ($pair in $env:RUNNER_EXTRA -split ';') {
        $n, $v = $pair -split '=', 2 | ForEach-Object { $_.Trim() }
        if ($n -match '^LARP_[A-Z0-9_]+$' -and $null -ne $v) { Set-Item "env:$n" $v; Write-Host "extra switch: $n=$v" }
        elseif ($n) { throw "RUNNER_EXTRA: not a LARP_NAME=value pair: $pair" }
    }
}

$logs = Join-Path $here 'logs'
New-Item -ItemType Directory -Force $env:LARP_CACHE_DIR, $env:LARP_DATA_DIR, $logs | Out-Null
$log = Join-Path $logs 'play.log'
Set-Location $here
$args_ = @('run', "`"$title`"", '--execute')
if ($SeriesS) { $args_ += @('--console', 'series-s') }
if ($opt['stream_budget'] -ne 'default') { $args_ += @('--stream-budget', $opt['stream_budget']) }
$args_ += '--'
if (-not $Intro) { $args_ += '-skipToIIS' }
$buildFile = Join-Path $here 'BUILD.txt'
if (Test-Path -LiteralPath $buildFile) { Write-Host (Get-Content -LiteralPath $buildFile -TotalCount 1) }
Write-Host "game: $title, as an Xbox Series $(if ($SeriesS) { 'S' } else { 'X' })"
Write-Host "options.ini: $($opt['frame_rate']) frames a second, stream budget $($opt['stream_budget'])"
Write-Host "log:  $log"
$p = Start-Process -FilePath (Join-Path $bin 'larp.exe') -ArgumentList $args_ -NoNewWindow -PassThru `
    -RedirectStandardOutput $log -RedirectStandardError "$log.err"
$null = $p.Handle
$p.WaitForExit()
Get-Content "$log.err" | Add-Content $log
Remove-Item -LiteralPath "$log.err"
Write-Host "exit $($p.ExitCode)"
exit $p.ExitCode
