# Changes against LarpCity main `302350cd` (modified 2026-12-09 to 2026-12-13)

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
| Swap chain on its own queue; frame-generation pacing | `LARP_PRESENT_QUEUE`, `LARP_FG_PACE` | on | card-ready hitches 22 % -> 1.7 % at a card-bound place |
| Driver's background compile threads held on a few CPUs in play, released during a stall | `LARP_D3D_BACKGROUND_CPUS` | on with 12+ logical CPUs | one session |
| Streamed textures made on the storage worker | `LARP_TEX_AHEAD` | on | one session |
| The title's recording threads at a raised Windows priority (upstream #6004, its switch) | `LARP_OPT_RECORD_PRIORITY` | on | 3.6 ms a frame faster, in 58 of 61 back-to-back pairs |
| Frame generation: a late frame's generated pictures shown on an even grid | `LARP_FG_GRID` | on | picture-to-picture change median 3.4 -> 2.8 ms, largest 13.1 -> 11.2 ms |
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
  `LARP_FG_GRID`, `LARP_KEEP_DRAWN_FLOOR_MB=512` and `LARP_SHADER_OPT=767` (table above). Each can be
  turned off in `user.env` (see the launcher).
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
