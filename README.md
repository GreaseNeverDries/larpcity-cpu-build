# LarpCity CPU build

A version of [LarpCity](https://github.com/larpcity/larp) that asks less of the processor. It is for PCs
where the processor, not the graphics card, holds the frame rate back (for example an Intel Core of the
6th to 10th generation with a fast NVIDIA card).

You install it **on top of** the LarpCity that AmericasLauncher sets up. It takes about ten minutes, and
one double-click undoes it.

## How to install

**You need**

- Windows 10 or 11.
- An **NVIDIA** graphics card. (AMD cards: see [Questions](#questions).)
- An Intel processor of the 6th generation (2015) or later, or an AMD Ryzen.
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
   **[larpcity-cpu-06d5acce.zip](https://github.com/GreaseNeverDries/larpcity-cpu-build/releases/download/cpu-06d5acce/larpcity-cpu-06d5acce.zip)**
   (19 MB).
2. Right-click the downloaded file and choose **Extract All...**. This matters: the installer does not
   work from inside the zip file.

### Step 4: install it

1. Open the new folder and double-click **install.cmd**.
   If Windows asks whether you really want to run it, choose **Run** (or **More info**, then
   **Run anyway**).
2. A black window opens. It finds LarpCity by itself. When it says **DONE**, press any key to close it.

If it says something else, it tells you what to do. See also [If something goes wrong](#if-something-goes-wrong).

### Step 5: play

1. In the launcher, on the **Larpcity (Community)** card, click
   **Play Series X** if your graphics card has 16 GB of memory or more, or **Play Series S** if it has less.
2. **The first start is slow.** A counter at the top of the game window goes up to 100 %. The game does
   not react to the controller or keyboard until then. This is normal: leave it alone and wait. It took
   about half an hour on the PC this was made on, and it can be shorter or a good deal longer on yours.
   Later starts are quick.
3. When the screen turns grey, press **Start** or **A** on the controller (or **Enter** on the keyboard).

### Two things to remember

- **Do not click Install or Update for Larpcity (Community) in the launcher any more.** That puts the
  launcher's own version back. If it happened anyway, double-click **install.cmd** again.
- **To remove this build**, close the game and double-click **uninstall.cmd**. Your saves and settings
  are not touched, by install or by uninstall.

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

**What does it change?** Only how the program uses the processor: the picture, the saves and the game
are the same. On the PC it was made on (i9-9900K, RTX 5070 Ti, Series X mode, 2560x1440) the game's own
frame rate in the city, before frame generation, is 23-25 a second, with the processor as the limit.
Your numbers will differ.
The list of changes is in [CHANGES.md](CHANGES.md).

**Is it safe?** It replaces three things in the LarpCity folder (`bin\larp.exe`, `bin\launch.ps1`,
`bin\shader-replace`) and keeps the launcher's own copies beside them, named `.stock`. uninstall.cmd puts
those back. No game files are in this download.

**I have an AMD graphics card.** This build was made from LarpCity's NVIDIA version and has not been
tried on an AMD card. LarpCity has its own AMD version with fixes that are not in here, so use that one.
The installer warns you if it finds no NVIDIA card.

**Does it have DLSS 5?** No. DLSS 5 neural rendering needs an RTX 50 card and is left out. DLSS and FSR
upscaling, Reflex and HDR are LarpCity's own and work as before.

**Does it have frame generation?** It is switched off in this package: the package is only the work that
makes the game itself run faster. The F10 menu's frame generation row does nothing while it is off. To
use LarpCity's frame generation anyway, make a text file `user.env` beside `options.ini` in the LarpCity
folder with the one line `LARP_FRAME_GENERATION=` in it.

**Where do photo mode's photos go?** Into a folder `larp photos` in your Pictures folder; the program
makes the folder at the first photo. Each photo is a full-size `.png`; on an HDR screen there is also a
`.jxr` file with the HDR picture. This is new in the sixth release and has not been tried in the game yet:
if the game says it could not save a photo, please tell us.

**The frame-rate cap.** `frame_rate` in `options.ini` is 30, 40 or 60. Start with the highest one the game
holds steadily while driving in the city; the PC this was made on holds 30.

## Technical details

This part is for people who want to know more or build it themselves.

### Status

LarpCity main at `0c8b85aa` (2026-12-14) with the changes in [CHANGES.md](CHANGES.md). LarpCity's own
README is [README-LarpCity.md](README-LarpCity.md).

The numbers above are from the same code with DLSS 5 still in it, played for hours on earlier builds. This
exact build (without DLSS 5) was built on the test PC and passed its test suite (3,325 tests, none
failing), a dry run and a virus scan; it has not been played. The fifth release was installed on a second
PC (a newer Intel processor, an older NVIDIA card), whose owner reports a clearly higher frame rate and
smooth play; there are no measurements from that PC. The code it shares with the played build was measured
on one PC only; other cards, Series S mode and play without frame generation are untested by measurement.
Photo mode's saving is new and untried in the game. The package was tested over the files of LarpCity
v1.3.1-rc.3.

### What the installer does

`install.cmd` runs `install.ps1`. It looks for the launcher's LarpCity folder
(`%LOCALAPPDATA%\CNF-Larp-Community`, or the folder you moved it to with the launcher's gear menu),
keeps the launcher's `bin\larp.exe`, `bin\launch.ps1`, `bin\shader-replace\` and `BUILD.txt` as `*.stock`,
and copies this build's files over them. Saves, settings, `options.ini`, the shader cache and the DLSS,
FSR and Direct3D files are not touched.

- Another folder: `install.cmd -Folder "D:\path\to\LarpCity"`.
- No questions at a warning: `install.cmd -Yes`.
- Undo: `uninstall.cmd` (the same as `install.cmd -Restore`).

### Settings

- HDR is off unless you turn it on: F10, or a line `LARP_HDR=1` in a file `user.env` beside
  `options.ini` (Windows HDR must be on).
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
