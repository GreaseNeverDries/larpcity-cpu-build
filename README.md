# LarpCity CPU build, now with DLSS 5

A version of [LarpCity](https://github.com/larpcity/larp) that asks less of the processor. **Since the
seventh release it is the DLSS 5 build for NVIDIA GeForce RTX 50 cards:** DLSS 5 neural rendering, DLSS
frame generation 3x with its own pacing, and Ray Reconstruction, set up the way they are played on the PC
this is made on. (The sixth release, without DLSS 5, is still on the releases page for other cards.)

You install it **on top of** the LarpCity that AmericasLauncher sets up. It takes about ten minutes, and
one double-click undoes it.

## How to install

**You need**

- Windows 10 or 11.
- An **NVIDIA GeForce RTX 50** graphics card (5060 to 5090). DLSS 5 needs one.
- An Intel processor of the 6th generation (2015) or later, or an AMD Ryzen.
- **NVIDIA's four DLSS files** (step 3b): they are not in this download.
- Your own copy of the game, unpacked on your PC.

### Step 1: AmericasLauncher

*Already using AmericasLauncher with your game folder set? Go to step 2.*

1. Download the newest launcher: open
   [AmericasLauncher's download page](https://github.com/isaac-btw/AmericasLauncher/releases/latest) and
   click the file that ends in `-win-x64.zip`.
2. Right-click the downloaded file and choose **Extract All...**.
3. In the new folder, start **AmericasLauncher**.
   If Windows shows a blue box "Windows protected your PC", click **More info**, then **Run anyway**.
4. In the launcher, click **Settings** on the left and pick your **Game Folder** and **Game Executable**.

The launcher's own guide has pictures of these screens:
[How to Use](https://github.com/isaac-btw/AmericasLauncher#how-to-use).

### Step 2: let the launcher install LarpCity

1. In the launcher, click **Launch** on the left, then **CNF**.
2. Click the card **Larpcity (Community)**.
3. Click **Install**, then **Install last**.
4. Wait until it has finished. The box at the bottom of the launcher shows what it is doing. This is a
   large download.

Do not press Play yet.

### Step 3: download this build

1. Download
   **[larpcity-dlss5-6ca83fde.zip](https://github.com/GreaseNeverDries/larpcity-cpu-build/releases/download/dlss5-6ca83fde/larpcity-dlss5-6ca83fde.zip)**
   (22 MB).
2. Right-click the downloaded file and choose **Extract All...**. This matters: the installer does not
   work from inside the zip file.

### Step 3b: NVIDIA's DLSS files

They are NVIDIA's, and LarpCity never ships them, so they are not in the zip. Put these four in the folder
**`dlss`** inside the folder you just extracted (next to `install.cmd`):

| File | For | Without it |
|---|---|---|
| `nvngx_dlss.dll` | DLSS upscaling | the launcher's own copy is used |
| `nvngx_dlssd.dll` | Ray Reconstruction | Ray Reconstruction stays off |
| `nvngx_dlssg.dll` | DLSS frame generation | DLSS frame generation stays off |
| `nvngx_dlssnr.dll` | DLSS 5 | DLSS 5 stays off |

The installer copies a file only if it carries NVIDIA's own valid signature, and for DLSS 5 only NVIDIA's
official version 310.9.16.0, which LarpCity pins by its SHA-256
(`2BC19BC09A7B89DD44F73E2AC0108FCC586E2154BDD0830F242F4F040E28789F`). LarpCity's own notes
([docs/dlss5.md](docs/dlss5.md)) name NVIDIA's RTX Remix 1.6.1 as where that DLSS 5 file comes from; if the
person who sent you this gave you the four files, use those.

### Step 4: install it

1. Open the new folder and double-click **install.cmd**.
   If Windows asks whether you really want to run it, choose **Run** (or **More info**, then
   **Run anyway**).
2. A black window opens. It finds LarpCity by itself. When it says **DONE**, press any key to close it.
   It also turns on, in the game's settings: DLSS upscaling, DLSS frame generation 3x, Ray Reconstruction
   and DLSS 5 (your settings from before are kept as `settings.ini.before-dlss5`; `install.cmd
   -KeepSettings` leaves them alone). If it says **STILL MISSING**, a DLSS file is missing (step 3b).

If it says something else, it tells you what to do. See also [If something goes wrong](#if-something-goes-wrong).

### Step 5: play

1. In the launcher, on the **Larpcity (Community)** card, click
   **Play Series X** if your graphics card has 16 GB of memory or more, or **Play Series S** if it has less.
2. **The first start is slow.** A counter at the top of the game window goes up to 100 %. The game does
   not react to the controller or keyboard until then. This is normal: leave it alone and wait. It took
   about an hour on the PC this was made on (this release's shader translator is new, so every shader is
   translated once again), and it can be shorter or a good deal longer on yours.
   Later starts are quick.
3. When the screen turns grey, press **Start** or **A** on the controller (or **Enter** on the keyboard).

### Two things to remember

- **Do not click Install or Update for Larpcity (Community) in the launcher any more.** That puts the
  launcher's own version back. If it happened anyway, double-click **install.cmd** again.
- **To remove this build**, close the game and double-click **uninstall.cmd**. Your saves are not
  touched. The DLSS files and picture settings stay; the launcher's own version reads the same settings.

### In the game

- **F10**: the settings menu. The Picture page has frame generation (3x) and Ray Reconstruction; the DLSS 5
  page has its look (the installer sets the test PC's: natural style, intensity 2.0, local tone 0.0,
  local structure 0.6, skin structure 0.6).
- **F11**: DLSS 5 on or off. **Ctrl+F11**: half the screen with DLSS 5, half without. DLSS 5 is on again
  at every start.
- **HDR10** is used when Windows HDR is on; DLSS 5 then works through its HDR bridge.

## If something goes wrong

| What you see | What to do |
|---|---|
| "I could not find LarpCity on this PC" | Do step 2 first, then double-click install.cmd again. |
| "The game is running" | Close the game, then double-click install.cmd again. |
| "This was started from inside the zip file" | Right-click the zip file, choose **Extract All...**, and use install.cmd in the new folder. |
| A warning about the graphics card or the processor | Read it. Press Enter to stop without changing anything. |
| The game does not start, or the picture is broken | Double-click **uninstall.cmd**. That gives you the launcher's own LarpCity back. Then tell whoever sent you this what happened. |
| The game sits at a counter for a long time | That is the first start (step 5). Wait for 100 %. |
| It ran well, and after a launcher update it runs like before | The launcher put its own version back. Double-click install.cmd again. |

## Questions

**What does it change?** How the program uses the processor, and the picture: DLSS 5, frame generation
and Ray Reconstruction on, as on the test PC. The saves and the game are the same. On the PC it was made on (i9-9900K, RTX 5070 Ti, Series X mode, 2560x1440) the game's own
frame rate in the city, before frame generation, is 23-25 a second, with the processor as the limit.
Your numbers will differ.
The list of changes is in [CHANGES.md](CHANGES.md).

**Is it safe?** It replaces three things in the LarpCity folder (`bin\larp.exe`, `bin\launch.ps1`,
`bin\shader-replace`) and keeps the launcher's own copies beside them, named `.stock`. uninstall.cmd puts
those back. It adds NVIDIA's signed DLSS files you give it and sets the picture settings (step 4). No game
files and no NVIDIA files are in this download.

**I have an AMD graphics card.** This build was made from LarpCity's NVIDIA version and has not been
tried on an AMD card. LarpCity has its own AMD version with fixes that are not in here, so use that one.
The installer warns you if it finds no NVIDIA card.

**Does it have DLSS 5?** Yes, since the seventh release, on RTX 50 cards through NVIDIA's driver. It runs
once a frame, before frame generation, so the generated pictures have it too. On the test PC it costs
about 4 ms of the card's time a frame.

**Does it have frame generation?** Yes: DLSS frame generation, 3x after install (F10 changes it). Its
pictures are paced by this build: each is shown at its content's time plus one small delay. With frame
generation off, each frame is shown on an even beat the same way (as a console does), not the moment the
card finishes it.

**Where do photo mode's photos go?** Into a folder `larp photos` in your Pictures folder; the program
makes the folder at the first photo. Each photo is a full-size `.png`; on an HDR screen there is also a
`.jxr` file with the HDR picture. This is new in the sixth release and has not been tried in the game yet:
if the game says it could not save a photo, please tell us.

**The frame-rate cap.** `frame_rate` in `options.ini` is 30, 40 or 60: the game's own frames, before frame
generation (30 with 3x = 90 pictures a second). Start with the highest one the game holds steadily while
driving in the city; the PC this was made on holds 30.

## Technical details

This part is for people who want to know more or build it themselves.

### Status

LarpCity main at `76a835b5` (2026-12-15, from LarpCity's own host `git.larpcity.xyz`) with the changes in
[CHANGES.md](CHANGES.md). LarpCity's own README is [README-LarpCity.md](README-LarpCity.md).

The seventh release's `larp.exe` is built from the same source as the program played on the test PC
(i9-9900K, RTX 5070 Ti 16 GB, 32 GB, Series X mode, 2560x1440, HDR) since 2026-12-15 15:15, with the
same profile and processor target; the test PC's own build of it has been played with DLSS 5, frame
generation 3x and Ray Reconstruction. This package was installed over a copy of the test PC's LarpCity
folder by `install.cmd`, which copied the three missing NVIDIA files, refused a cut-down DLSS 5 file and
set the picture settings, and started once on test saves: DLSS 5 through NVIDIA's driver with the
installer's tuning, DLSS frame generation 3x, Ray Reconstruction and HDR10 all came up, no error lines,
a virus scan found nothing. That start was closed after about a minute of driving, so it says nothing
about the frame rate. In it the game reported finding no audio output; the same code had sound in the
test PC's other starts that hour, and the cause is not known: if the game is silent on your PC, please
tell us. Not tested at all: an AMD processor, another RTX 50 card, Series S mode, a PC without HDR.

### What the installer does

`install.cmd` runs `install.ps1`. It looks for the launcher's LarpCity folder
(`%LOCALAPPDATA%\CNF-Larp-Community`, or the folder you moved it to with the launcher's gear menu),
keeps the launcher's `bin\larp.exe`, `bin\launch.ps1`, `bin\shader-replace\` and `BUILD.txt` as `*.stock`,
and copies this build's files over them. It copies NVIDIA's DLSS files from the `dlss` folder beside it
(or `-Dlss <folder>`) into `bin\dlss` after checking each one's signature, keeping one that was there as
`*.stock`, and sets the picture settings named in step 4 in `data\7952987A\settings.ini`. Saves,
`options.ini`, the shader cache and the FSR and Direct3D files are not touched.

- Another folder: `install.cmd -Folder "D:\path\to\LarpCity"`.
- No questions at a warning: `install.cmd -Yes`.
- DLSS files from another folder: `install.cmd -Dlss "D:\path\to\folder"` (searched with its subfolders).
- Picture settings left as they are: `install.cmd -KeepSettings`.
- Undo: `uninstall.cmd` (the same as `install.cmd -Restore`).

### Settings

- HDR10 is on whenever Windows HDR is on. Never HDR: a line `LARP_HDR=0` in a file `user.env` beside
  `options.ini`. DLSS 5 off at start too: `LARP_DLSS5_START=`.
- Any switch of this build can be set the same way in `user.env`, one `LARP_NAME=value` a line.
  `bin\launch.ps1` lists them with what turns each off.
- The game commits about 24 GB of memory. With 32 GB of RAM, a page file of fixed size (40 GB on the
  measured PC) stopped a freeze that came when Windows ran out of commit.
- After changing the DLSS mode in play, restart the game.

### Known problems

- Voices of pedestrians and events can be heard from too far away. Not solved. The audio switches are
  one suspect: to test, put `LARP_OPUS=`, `LARP_APU_AHEAD=0`, `LARP_DSP_AHEAD=0`, `LARP_AUDIO_HELPER=`
  and `LARP_XMA_PRIORITY=1` in `user.env`.
- `LARP_D3D_BACKGROUND_CPUS` and `LARP_TEX_AHEAD` are the newest switches and have few play sessions
  behind them. If stalls get worse: `LARP_D3D_BACKGROUND_CPUS=0` and `LARP_TEX_AHEAD=0` in `user.env`.

### Build it yourself

Git, Visual Studio Build Tools (C++ workload) and rustup, then in the repository's folder, with the
game closed:

```powershell
.\build.ps1
```

It builds `larp.exe` (about 7 minutes on 8 cores) with the play-session profile in
`pgo\merged.profdata` and writes the install package to `dist\`.

### Licence and credits

GPL-3.0, as LarpCity ([LICENSE](LICENSE)). The CPU speed-ups marked "Bandaid" are ported from
[dasidk/bandaid](https://github.com/dasidk/bandaid). `third-party\` holds libdeflate and Opus under
their own licences. No game files are here or in the package.
