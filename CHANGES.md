# Changes against LarpCity main `76a835b5` (modified 2026-12-09 to 2026-12-15)

## Seventh release: the DLSS 5 build (2026-12-15)

The program is the one played on the test PC since 2026-12-15 15:15 (its source, built with `build.ps1`):

- **LarpCity main `0c8b85aa` -> `76a835b5`** (two merges, 58 upstream commits; fetched from LarpCity's own
  host `git.larpcity.xyz`). Upstream's new shader translator means one long first start.
- **DLSS 5 neural rendering is in again** (NGX Feature 18 through NVIDIA's driver on RTX 50; from LarpCity
  pull requests #3157 / #3190, not merged there, plus local work: HDR bridge, F10 sliders, F11 and Ctrl+F11,
  `LARP_DLSS5_START`). The launcher turns it on at every start and turns on its HDR bridge
  (`LARP_DLSS_NR_HDR=1`, curve `maxrgb`).
- **Ray Reconstruction** (LarpCity pull request #5866, not merged there): the F10 Picture row, which the
  installer turns on.
- **Frame generation on, with this build's pacing:** the launcher sets `LARP_PRESENT_QUEUE=own`,
  `LARP_FG_PACE=steady,trail,follow` and `LARP_FG_GRID=true` again, and no longer sets
  `LARP_FRAME_GENERATION=off`; the installer sets DLSS frame generation 3x.
- **Even show (new, `LARP_EVEN_SHOW`, on):** with frame generation off, each frame is shown at its title's
  present plus one delay once the card has made it, instead of the moment the card finishes it. Test PC,
  frame generation off, one start switching every 5 s: frames 5+ ms off the one before 26 % -> 8 %
  (PresentMon on screen 22 % -> 15 %), no frame-rate cost, about 5-6 ms more latency.
- **HDR10 on when Windows HDR is on** (`LARP_HDR=1` in the launcher; with Windows HDR off it stays SDR).
- **NVIDIA's DLSS files are in the package** (`dlss\`: DLSS 310.9.16 from NVIDIA's DLSS kit, DLSS 5
  310.9.16.0 from NVIDIA's RTX Remix 1.6.1, all unchanged); the installer copies them into `bin\dlss`
  (signature checked; DLSS 5's by LarpCity's pinned SHA-256) and sets the picture settings.
- The profile in `pgo\merged.profdata` is new (merge 21's, a 9-minute drive on the test PC).

The table below is the CPU work carried since the first releases; where it says "off since the fifth
release" for frame generation's pacing, the seventh release turns those on again.


Everything below is off in the code unless its switch is set; `package\bin\launch.ps1` sets the ones
marked "on".

| Part | Switch | Launcher | Measured on the one test PC |
|---|---|---|---|
| Batched executes, libdeflate, lean heap lookups and copies, in-place reads (ported from Bandaid 1.0.7) | `LARP_EXEC_BATCH`, `LARP_INFLATE`, `LARP_HEAP_LOOKS`, `LARP_HEAP_COPY_COMPACT`, `LARP_INPLACE` | on | |
| Command-list deferral (Bandaid) | `LARP_DEFER`, `LARP_REPLAY`, `LARP_EXEC_HELP` | off | made frame times uneven |
| Native code for the game's `clzero` loops on Intel | `LARP_ZERO_NATIVE` | on | emulated exceptions 29,200 -> 2,400 a second |
| View-heap pass on its own thread | `LARP_HEAP_AHEAD` | on | 21.2 -> 22.9 fps, slowest tenth 17.5 -> 21.1 |
| Host copies of small buffers from standing heaps, made once, made ahead | `LARP_COPY_SLABS`, `LARP_ONE_MAKER`, `LARP_BUFFER_AHEAD` | on | longest heap pass 449 -> 11 ms |
| Audio decodes on helper threads at Pro Audio priority, libopus | `LARP_OPUS`, `LARP_APU_AHEAD`, `LARP_DSP_AHEAD`, `LARP_AUDIO_HELPER`, `LARP_XMA_PRIORITY` | on | |
| Swap chain on its own queue; frame-generation pacing | `LARP_PRESENT_QUEUE`, `LARP_FG_PACE` | off since the fifth release (frame generation is off in the package) | with frame generation: card-ready hitches 22 % -> 1.7 % at a card-bound place |
| Driver's background compile threads held on a few CPUs in play, released during a stall | `LARP_D3D_BACKGROUND_CPUS` | on with 12+ logical CPUs | one session |
| Streamed textures made on the storage worker | `LARP_TEX_AHEAD` | on | one session |
| The title's recording threads at a raised Windows priority (upstream #6004, its switch) | `LARP_OPT_RECORD_PRIORITY` | on | 3.6 ms a frame faster, in 58 of 61 back-to-back pairs |
| Frame generation: a late frame's generated pictures shown on an even grid, or each at its content's time (`true`) | `LARP_FG_GRID` | off since the fifth release | with frame generation: picture-to-picture change median 3.4 -> 2.8 ms, largest 13.1 -> 11.2 ms |
| Frame generation off, whatever the F10 row says | `LARP_FRAME_GENERATION=off` (LarpCity's switch) | on | |
| LarpCity's four card-path changes of 2026-12-13 (#5071 heap-pass skip and piece bound, #6494 copy layout, #6189 graphics turn and frame generation's lists as submissions, #4404 grouped mip barriers) behind switches | `LARP_HEAP_TAKEN_SKIP`, `LARP_PIECE_BOUND`, `LARP_FOOTPRINTS=new`, `LARP_GRAPHICS_TURN=turn`, `LARP_MIP_WAVES=waves`; `LARP_FG_FLIGHT` (on unless `off` since the sixth release; it acts only with frame generation) | off | with all on, the card stopped answering once in two starts; with the last two on, the graphics device was lost after 46 and 85 minutes of play with frame generation; cause not found, so the card is sent what the fourth release sent |
| Streamed-memory pages given back stay committed, zeroed at the next hand-out | `LARP_ARENA_KEEP` (MB) | off | not judged yet |
| One upload arena made at a time (racing threads made nine 32 MB arenas in one frame: a 1 s frame, once in 46 min) | none | built in | not seen again in one session |
| Once-a-minute memory line (card, process, system); a device removal's log line says the memory and, with `LARP_D3D12_DRED=faults`, the page fault | `LARP_SESSION_WATCH` (0 = off), `LARP_D3D12_DRED` | line built in; DRED off | |
| Pipelines drawn in earlier runs kept made down to 512 MB of Windows memory headroom (built in: 4 GB) | `LARP_KEEP_DRAWN_FLOOR_MB` | on (512) | 588 of 4,787 were kept with the built-in floor |
| Shader optimiser's two opt-in passes (upstream's switch) | `LARP_SHADER_OPT` | on (767) | the title's compute passes 14.3 -> 11.5 ms a frame on the card |
| Frame generation's evaluations on a compute queue of ours | `LARP_NR_QUEUE` | off | 1.0 ms a frame slower than the graphics queue |
| Storage threads' priority raised while streaming | `LARP_DSTORAGE_RAISE` | off | no gain (frame 41.8 vs 41.7 ms, hitches no fewer) |
| F10 values stepped on a timer, for measuring | `LARP_SETTINGS_SWEEP` | off | |
| Table-list fast paths, records read once | `LARP_DEPTH_STEADY`, `LARP_PLACED_STEADY`, `LARP_RECORD_ONCE`, `LARP_QUICK_TEXTURE` (0 = before) | built in | |
| Long-frame probe: log lines for frames of 90 ms or more | `LARP_LURCH_MS` (0 = off) | built in | |
| No Windows cursor over the game window (the map keeps its own pointer; the F10 menu is keyboard and pad) | none | built in | |
| F10 rows: HDR output and nits, vignette, film grain, lens flares, field of view, weather fix | | | |
| Build: `target-cpu=skylake`, fat LTO, one codegen unit, profile-guided (`build.ps1`) | | | layer's submit time -25 to -30 % |

Where upstream and this work meet (merge of 2026-12-11, 99 upstream commits):
- A buffer object's copy on the card comes from a standing heap first (`LARP_COPY_SLABS`, no runtime call);
  when none is in stock or the copy is 1 MiB or larger, upstream's placement in the layer's card heaps
  (#5119) makes it, and only then a committed buffer.
- Presents are counted as upstream counts them (#5120: only those the swap chain took); the pacing clocks
  of `LARP_PRESENT_QUEUE` / `LARP_FG_PACE` still follow every Present call.
- Upstream's pad-cursor code (#3562) is in, except that opening the F10 menu does not put the Windows
  arrow back over the game.

Since the fifth release (`cpu-7947a024`, LarpCity main `27febd26`):
- **Photo mode saves its photos** (LarpCity pull request #3197, not yet in LarpCity main, with HDR added):
  a photo taken in the game is saved as a full-size `.png` in a folder `larp photos` in your Pictures folder,
  which the program makes; on an HDR10 screen a `.jxr` with the HDR picture is saved beside it. Another
  folder: `LARP_PHOTO_DIR=<folder>` in `user.env`. New in this release and not yet tried in the game.
- LarpCity's 74 commits up to `0c8b85aa` (2026-12-14) are in. For the frame rate: draws counted per list
  instead of on one shared cache line (#6453), mip textures made ahead of the submitting thread (#6457),
  unsent mip reads served from upload memory (#6555), the world's load pipelines kept by default (#6458),
  upload arenas of 32 MiB with pieces up to 16 MiB (#6738), a view lookup on every heap write without a
  lock (#1260), storage threads that keep their read and unpack buffers (#6756, in place of this work's own
  version of the same), and fewer barriers after ray-tracing builds (#6757). Fixes: every ray-tracing build
  bounded by the range the game gave it (#6369, NVIDIA Xid 13/109), texture aliases refreshed after writes
  (#6697), unsafe shadow fallbacks refused (#6706), no pipeline retries after a device loss (#4682), the
  controller-disconnected screen (#6582), shop menus with keyboard driving (#6718) and the
  weapon wheel keys (#6583). Also new upstream: one draw-distance scale (#6574) and DLSS preset K by
  default on RTX 20 and 30 cards (#6611).
- The removals and hangs of the graphics device that builds of 2026-12-13 had on the test PC: five of the
  six were the NVIDIA shader heap at its default of 512 MiB, not LarpCity's card-path changes (with all four
  changes on, the build hung after 8.2 and 8.7 minutes at 512 MiB and ran 27 and 32 minutes clean at
  2048 MiB). LarpCity names the fix at every start while the heap is at its default (`[advisor] NVIDIA
  shader heap is at default 512 MiB`): `larp.exe nv-profile --mb 2048`, once, from an Administrator
  PowerShell (see README-LarpCity.md). The four changes stay behind their switches here.
- The first start after this update translates every shader again (LarpCity changed its translator): one
  long warm-up at the start screen, once (48 minutes on the test PC). Wait for the counter to reach 100 %.

Since the fourth release (`cpu-a472cf7f`, LarpCity main `302350cd`):
- **Frame generation is off in the package** (`LARP_FRAME_GENERATION=off` in the launcher), and the pacing
  switches made for it are no longer set: without generated pictures the swap chain's own queue is one more
  copy of every frame. The package is the processor and streaming work only. To use the F10 row again: a
  line `LARP_FRAME_GENERATION=` in `user.env`.
- LarpCity's 24 commits up to `27febd26` (2026-12-13) are in. Among them: mip uploads of large texture
  batches indexed (#4404), the list of pipelines to preload kept per pipeline (#5983), mouse capture taken
  again after the map or F10 (#6492), the headlights button by layout (#6495), Space jumps on boats (#1954).
  Four of them change what reaches the graphics card (#5071, #6494, #6189, the barrier grouping of #4404);
  here each sits behind a switch that is off (table above), because builds with them on lost the graphics
  device.
- A frame of about one second when many textures streamed at once is fixed (one upload arena made at a
  time).
- The log has a memory line once a minute, and a graphics device removal's line says how much memory the
  PC, the program and the card had, and after which call of the program the removal was first seen.
- The first start after this update translates every shader again (LarpCity changed its translator and
  the preload list's format): one long warm-up at the start screen, once. Wait for the counter to reach
  100 %.

Since the third release (`cpu-153d21c4`, LarpCity main `c35dbc4c`):
- LarpCity's 13 commits up to `302350cd` (2026-12-13) are in, none of them in conflict with this work:
  memory-copy heaps made outside a shared lock (#6433), a full texture heap refuses a texture without
  searching its free space (#3700), the shader clean-up removes some multiply guards with an identical
  result (#6284), the shadow cascade tile list read in the right format (#6313, one replacement shader),
  the list of pipelines to preload kept when two frame generation switches change (#6448), and a
  streaming fix for cards with less memory than the console's (#2203).
- The first start after this update translates every shader again (LarpCity changed its translator):
  one long warm-up at the start screen, once. Wait for the counter to reach 100 %.

Since the second release (`cpu-1e255200`, LarpCity main `540346c1`):
- LarpCity's commits up to `c35dbc4c` (2026-12-13) are in. Among them: the sun-shadow "squares of sunlight"
  fix (#6164), the water fringes (#6271),
  F10 opens in the new look by default (#6359), opt-in smooth keyboard steering (#4329), the title's
  render scale (#5288), the alias pool shared by need on 10-16 GB NVIDIA cards (#6192, saves memory),
  NVIDIA preload workers placed on physical cores (#6307), recording-thread priority (#6004) and
  hardened DLL loading (#2027).
- Four switches measured on the test PC are now on in the launcher: `LARP_OPT_RECORD_PRIORITY`,
  `LARP_FG_GRID` (off again since the fifth release), `LARP_KEEP_DRAWN_FLOOR_MB=512` and
  `LARP_SHADER_OPT=767` (table above). Each can be turned off in `user.env` (see the launcher).
- Frame generation's history resets are logged every 5 seconds with their causes (no submitted dispatch,
  no camera, failures), in every build; before, only diagnostics builds had that line.
- The first start after this update translates every shader again (LarpCity changed its translator, and
  `LARP_SHADER_OPT` is part of the cache's key): one long warm-up at the start screen, once. Wait for the
  counter to reach 100 %.

Since the first release (`cpu-429bff7c`, LarpCity main `519e1a0b`):
- LarpCity's 37 commits up to `540346c1` are in. Among them: a faster texture decoder for processors
  with AVX2 (#4764), the rewrite of how a draw waits for its pipeline (#1642, taken whole; this work's
  hooks sit in the wait itself, beside it), submissions split where the barrier rules ask for it (#3330),
  shader translation fixes (#4916, #4694, #5980) and a quicker shader decode (#2088).
- The long-frame probe lets go of every thread handle and opens the threads again at each listing
  (a kept handle could go on reading a thread that had ended).
- The keeper of `LARP_D3D_BACKGROUND_CPUS` reads the count of waiting draws before each sleep (a wait
  that began at the wrong moment could leave the driver's threads held for up to 2 s).
- `LARP_LURCH_MS` and `LARP_D3D_BACKGROUND_CPUS` no longer count as a change of the pipelines'
  description, so setting either keeps the list of pipelines to preload.
- The first start after this update translates every shader again and the graphics driver compiles
  about a third of the pipelines again (LarpCity fixed its translator, so those shaders come out
  different): 23 minutes at the start screen on the test PC, once. Wait for the counter to reach 100 %.

Removed against the build these changes were made in: DLSS 5 neural rendering (the `dlssnr` module, its
F10 tab, F11 key, HDR bridge and `LARP_DLSS_NR*` switches). Upstream's CI workflows (`.github\`) are
left out of this repository.
