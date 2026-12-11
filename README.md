# LarpCity CPU build (no DLSS 5)

[LarpCity](https://github.com/larpcity/larp) (main at `519e1a0b`, 2026-12-11) with extra work on the
processor side, for PCs where the processor and not the graphics card holds the frame rate back.
LarpCity's own README is [README-LarpCity.md](README-LarpCity.md); what this build changes is in
[CHANGES.md](CHANGES.md).

DLSS 5 neural rendering is **not** in this build (it needs an RTX 50 card). DLSS and FSR upscaling,
frame generation, Reflex and HDR are LarpCity's, unchanged.

**Status:** the numbers below are from the same code with DLSS 5 still in it, played for hours. This
exact build (without DLSS 5, on LarpCity's code of 2026-12-11) has been started once on the test PC:
it reached the start screen with DLSS and frame generation up and no errors. It has not been played
yet. If it misbehaves, `install.cmd -Restore` puts the launcher's own files back.

## What you need

- A processor from Intel's 6th generation (2015) or later, or an AMD Ryzen. The program is compiled for
  that level and does not start on older ones.
- The graphics card and Windows that LarpCity itself needs.
- AmericasLauncher with the game folder set.

It was measured on one PC only: i9-9900K, RTX 5070 Ti, 32 GB, Series X mode, 2560x1440 with DLSS
quality. There the game's own frame rate (before frame generation) is 23-25 a second in the city, and
the processor is the limit. Other cards, Series S mode and play without frame generation are untested.

## Install into AmericasLauncher

1. In AmericasLauncher, install **CNF-Larp** (Community or Original) with its Install button, start it
   once with Play, and close the game. This gives the folder with the DLSS, FSR and Direct3D files.
   The build was tested over the files of LarpCity v1.3.1-rc.3.
2. Download `larpcity-cpu-<id>.zip` from this repository's Releases and unzip it anywhere outside the
   CNF-Larp folder.
3. Double-click `install.cmd` in the unzipped folder. It finds the launcher's folder
   (`%LOCALAPPDATA%\CNF-Larp-Community`, `%LOCALAPPDATA%\CNF-Larp`, or the one you moved it to) and
   replaces `bin\larp.exe`, `bin\launch.ps1` and `bin\shader-replace\`. The launcher's own files are
   kept beside them as `*.stock`. Saves, settings and the shader cache are not touched.
   For a folder elsewhere: `install.cmd -Folder "D:\path\to\CNF-Larp"`.
4. In AmericasLauncher press **Play Series X** (16 GB cards) or **Play Series S**.
5. The first start makes its shaders and pipelines again: first at the start screen (wait there until
   the picture is smooth), then once more when the save loads. This took 26 minutes on the test PC and
   can take much longer when the graphics driver's own shader cache is large; the frame rate is poor
   until it is done. Later starts are quick.

**Do not use Install or Update for CNF-Larp in the launcher afterwards:** it puts its own `larp.exe`
back. If that happened, run `install.cmd` again.

To take it out: `install.cmd -Restore`.

## Settings

- `options.ini`: `frame_rate = 30` with frame generation on is what the measured PC runs.
- HDR is off unless you turn it on: F10, or a line `LARP_HDR=1` in a file `user.env` beside
  `options.ini` (Windows HDR must be on).
- Any switch of this build can be set the same way in `user.env`, one `LARP_NAME=value` a line.
  `bin\launch.ps1` lists them with what turns each off.
- The game commits about 24 GB of memory. With 32 GB of RAM, a page file of fixed size (40 GB on the
  measured PC) stopped a freeze that came when Windows ran out of commit.
- After changing the DLSS mode in play, restart the game.

## Known problems

- Voices of pedestrians and events can be heard from too far away. Not solved. The audio switches are
  one suspect: to test, put `LARP_OPUS=`, `LARP_APU_AHEAD=0`, `LARP_DSP_AHEAD=0`, `LARP_AUDIO_HELPER=`
  and `LARP_XMA_PRIORITY=1` in `user.env`.
- `LARP_D3D_BACKGROUND_CPUS` and `LARP_TEX_AHEAD` are the newest switches and have one play session
  behind them. If stalls get worse: `LARP_D3D_BACKGROUND_CPUS=0` and `LARP_TEX_AHEAD=0` in `user.env`.

## Build it yourself

Git, Visual Studio Build Tools (C++ workload) and rustup, then in the repository's folder, with the
game closed:

```powershell
.\build.ps1
```

It builds `larp.exe` (about 7 minutes on 8 cores) with the play-session profile in
`pgo\merged.profdata` and writes the install package to `dist\`.

## Licence and credits

GPL-3.0, as LarpCity ([LICENSE](LICENSE)). The CPU speed-ups marked "Bandaid" are ported from
[dasidk/bandaid](https://github.com/dasidk/bandaid). `third-party\` holds libdeflate and Opus under
their own licences. No game files are here or in the package.
