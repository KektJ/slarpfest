# slarpfest — a fork of funk-larp

[![License: GPL-3.0-or-later](https://img.shields.io/badge/license-GPL--3.0--or--later-blue.svg)](LICENSE)

**slarpfest** is an open-source fork of [funk-larp](https://github.com/funkyraptorzz/funk-larp) `v1.3.1`, itself a community-merged fork of [`larp`](https://github.com/larpcity/larp) (rebased onto **LarpCity `v1.2.6-rc.1`**). It keeps everything funk-larp does for flat frame pacing, stutter, memory stability and hybrid CPUs, and adds the newest upstream fixes and the measured winners of other forks (below).

> Releases are compiled with portable **`x86-64-v3`** (AVX2/FMA) and **auto-detect Intel Core i5/i7/i9, Core Ultra, and AMD Ryzen CPUs** out of the box — see the [CPU & GPU Guide](#cpu--gpu-guide) below.

**This repository and its releases contain NO game files, game code, or game assets.** You must supply your own copy of the game. Full upstream attribution is in [CREDITS.md](CREDITS.md).

---

## What's New in slarpfest v1.1.0

- **Atlas and Mid-Layer from the Atlas Package** (ciips/ATLAS, GPL-3.0), **on by default**:
  - **Atlas** makes graphics pipelines for the area ahead of you before the game asks for them, from the package's map tables. In a same-route test (RTX 4070 Ti, Series S 1440p) it removed a **6.2 s freeze** when a new pipeline was needed on the game thread: pipeline waits in play went from 54 (7.1 s) to 17 (0.27 s), the worst 10% of moments from 7.4 to 25.5 fps, and 90% of first uses were ready ahead.
  - **Mid-Layer** drops kept textures by distance from you instead of by age, and may keep more in spare card memory: about a quarter as many textures dropped and a sixth as many asked for again.
  - The player's position comes from the game's camera. `setup-runtime.cmd` fetches the tables (about 14 MB, SHA-256 pinned) into `bin\atlas\`, and the launcher copies them into the cache. Turn them off with `LARP_CHUNKS=0` and `LARP_MIDLAYER_BUDGET=0` (`docs/atlas.md`).
- **Cache and logs stay in the slarpfest folder** (`cache\`, `logs\`) instead of `%LOCALAPPDATA%\slarpfest`; `cache_dir = appdata` in `options.ini` keeps the old place.

**Cache: PARTIAL** coming from slarpfest v1.0.0 — no shader changes, but the cache's default folder moved: move `%LOCALAPPDATA%\slarpfest\cache` into `cache\` beside the launchers to skip recompiling (the launcher says so on first start).

## What Was New in slarpfest v1.0.0 (over funk-larp v1.3.1)

- **Faster replacement shaders from Dagorhir** (five, kept after an A/B; together about **3.5–4 ms a frame less GPU time** at DLAA 3440×1440):
  - `6d7fe7745ab9c6d8` ray-traced V-buffer ray binning: about 2.3 ms → under 0.35 ms (no `precise`, wave-uniform table loads, merged loads, debug counters compiled out, procedural primitives skipped).
  - `5cf00dc39042edaf` local-light shadow masks, `6318f669e4f17d65` final composite (FP16), `f8425d3c03df62a0` face network matrix multiply (FP16), `398971d1222d8f95` deferred ped material: about 0.25–0.5 ms each.
- **Latest LarpCity fixes** (merged `larpcity/larp` main at `4cca837`): DirectStorage archives read about 4× faster (a file handle per worker), descriptor stage tables swept outside the submit lock, stair-stepped tiled shadow edges on 32-lane NVIDIA fixed, SSR reflections no longer resolve in 4×4 squares, stale NVIDIA static-sampler pipeline blobs passed over, world LOD scale held at `lod_scale`, CPU reverb bypass, spatial audio fallback, Classic PC aircraft throttle on W/S, and many crash and safety fixes.
- **Frame generation from larp-dilih 1.2.4.2**: depth and motion-vector copies taken in turn (four pairs), FSR frame generation on cards where DLSS-G never was (RTX 20/30, GTX; DLSS upscaling kept), and HDR10 (PQ) for both DLSS-G and FSR frame generation.
- **CPU work off the submitting thread from LarpCeption (REA)**: mip textures made on the streaming workers, a cheaper view heap pass, and the lighting phase split in three across three workers with the heaviest phases first.
- **Replacement shaders from SomeRandomGame**: `CS_ProjectionIteration` (wind) and `CS_DepthUpscale`, plus `larp translate --only <hash>` for checking one program offline.
- **Launcher test options** (`bin\launch-slarpfest.ps1`): `-Profile` (card times, 60 fps cap), `-GpuBound` (DLAA, no frame generation), `-CpuBound` (DLSS ultra performance, no frame generation), `-ShaderReplace <folder>` and `-LogName <name>` for side-by-side tests.

**Cache: FULL** coming from funk-larp — the shader translator and replacement shaders changed, so the first launch recompiles.

---

## What slarpfest Keeps From funk-larp

FUNK combines **LarpCity `v1.2.6-rc.1`** (100% of `v1.2.5` + all 17 reviewed `v1.2.6-rc.1` Cache: NONE fixes) with our custom pacing/CPU/GPU work and the measured winners of **`larp-dilih 1.2.3`**, **`GIMZZY v3.0.0`**, **`cnf-extras`**, **`Whiplash`**, and **`Darner`**:

### Frame Pacing & Stutter Elimination
- **Sub-ms hybrid frame pacer (`sleep_precise`) + 40 FPS indoor speed fix**: eliminates Windows timer-overshoot sawtooth (`28 ↔ 56 ms` swings) and clamps the frame pacer floor to the title's `frame_rate` setting (`30` / `40` / `60`) so 40 FPS mode never fast-forwards 1.5× in light indoor scenes (while preserving 30 FPS cutscenes).
- **Standing buffer copy slabs + shared owned-buffer heaps + buffer ahead** (`LARP_COPY_SLABS`, `LARP_ONE_MAKER`, `LARP_BUFFER_AHEAD` + upstream `ownedslab` `#1717`): small per-frame D3D12 buffer copies come from standing heaps and prepare ahead of draws.
- **Lock-free GPU hot paths & VRAM stability** (LarpCity `v1.2.4`): seqlock fast paths in `regions`/`bufobj`/`finals`, coalesced copy-queue feeds, tiered WDDM residency priorities to prevent VRAM eviction stalls, atomic-free indirect clamp shader, and immediate copy-fence signaling to overlap upload with prep.
- **27% faster Wave32 shader translation + warm manifest startup** (LarpCity `v1.2.4`): bit-exact translator speedup (`#2233`), zero-copy pipeline catalog parsing (`#1997`), warm manifest (`#2007`), and opt-in `LARP_KEEP_WORLD_LOAD` / `LARP_QUAD_PREWARM`.
- **Render/recording thread priority + Windows boost + FTZ/DAZ denormal flush** (`LARP_RECORD_SIDE`, `LARP_PRIORITY_BOOST=keep`, `LARP_DENORMALS=flush` from `GIMZZY v3` / `larp-dilih 1.2.3`): dramatically cuts `>50 ms` spikes and stops long-session audio/CPU drift (fixed `kernel::SetThreadPriority` shadowing + non-clobbering hybrid P-core hints so `render` and all 8 `recording` threads actually hold priority **12**).
- **Opt-in `reflex_sleep = off` (`LARP_REFLEX_SLEEP=0`)**: keeps Streamline DLSS Frame Generation + PCL markers active while eliminating pre-tick CPU bubbles.
- **Hot-set pipeline pre-warmer + quad-variant fallback (`pipeline_wait_ms=0` / `pipeline_drop_ms=0` in `v1.2.1`)**: pre-warms gameplay PSOs on startup and waits cleanly for rare late compiles instead of dropping one-time sky/hair/tree/car LOD draws.

### Controllers, Input & Stability (LarpCity `v1.2.5` + FUNK `v1.3.0`)
- **Controller & map mouse cursor fix (`v1.3.0`)**: in `Auto` mode, using a controller immediately hides the OS cursor and releases mouse capture so bumping your mouse never spins the camera; closing the world map or F10 menu hides/re-captures instantly without needing a mouse jiggle (click the game window anytime to hand back to KB+M).
- **Full PS5 DualSense suite**: capacitive touchpad support, touchpad → View mapping, live F10 adaptive trigger intensity (Strong/Medium/Weak/Off), and live F10 light bar & USB haptics controls.
- **Input & settings resilience**: presenter-window Raw Input routing (`#2772`), F10 close never wedges input on stick drift/held keys, multi-key movement binds in `controls.ini`, UTF-16/ANSI `settings.ini` never wipes, and Italian translation added.
- **Crash, hang & audio fixes**: held queue waits/signals retain fence refs (`#3033`), spatial audio COM fallback (`#3179`), empty/sampler descriptor null-view safety (`#2493`/`#3196`), global atom table frame-1 hang, panic-safe `LoaderLock`, `XAsyncGetStatus` race, `VIEW_FINISH_GUARD` infinite-loop guard, duplicate migrated save slot fix, and Opus flush audio fix.

### CPU & Memory Stability
- **Smart CPU topology placement (`cores = fast` auto-detect)**:
  - Automatically switches to **`hybrid`** on `<14` P-thread hybrid Intel CPUs (Core Ultra 265KF / 285K, 12700K, 13600K/14600K): keeps game threads unbound across all cores with soft P-core hints while pinning background workers (DirectStorage, COM reaper, blob writer, watchdog, XMA audio) onto E-cores.
  - Automatically uses **`BindFast`** on 16+ fast-thread CPUs (**Intel Core i9-12900K/13900K/14900K** and **Dual-CCD Ryzen 9 X3D**).
  - Automatically runs unbound (`free`) on uniform CPUs (**Ryzen 7 5800X3D / 7800X3D / 9800X3D**).
- **Static load-time Zen 2 ISA patcher** (`clzero`, `monitorx`/`mwaitx`, SSE4a `insertq`): eliminates `#UD` kernel traps on Intel CPUs; automatically skips on AMD CPUs that support them natively.
- **Long-session RAM & commit control**: `mimalloc` commit purging, `LARP_WC_KEEP` (64 MB write-combined page reuse), `LARP_MEMORY_SAVER` (5 s idle shadow release), and commit-guard recovery hysteresis.

### GPU, Ray Tracing & Visuals
- **NVIDIA 32-lane whole-wave shadow & lighting fix** (`larp-dilih 1.2.3`): fixes 8×4 blocky lighting and lamp shadows on NVIDIA cards, allowing `bvh_quality=low` + `shadow_soft_shadows=low` + `rt_local_shadows=low` + `rt_directional_shadows=medium` to look clean while freeing substantial GPU headroom.
- **Blackwell / NVIDIA shader tuning**: `LARP_BVH_VEC16` (16B BVH loads decoupled from AMD waterfall loops), `LARP_NV_FAST_FLOAT`, `LARP_MEMORY_FAST_FAULT`, `LARP_BVH_SAME_PAGE`, `LARP_MESH_DYNAMIC_COUNTS`, `LARP_OPT_CFG_MERGE`.
- **DLSS NaN/Inf guard** (`ZerefDragnee1l`): prevents pink/white blob glitches.
- **Zero-recompile screen-effect toggles** (vignette, aim vignette, dark edges, DoF) + live F10 color grading + RTX 50-series 2×–6× MFG & Streamline HUD-less exclusion.
- **Flicker-free Ray Tracing, Mesh Shaders & Geometry (`v1.3.0`)**:
  - **NVIDIA mesh-shader stale user-data fix** (`LarpCity PR #2811`, approved): works around an NVIDIA RTX 20–50 driver bug where mesh-shader pixel programs read stale user-data rows from older draws, fixing disappearing/flickering trees, popping props, and flashing black/white objects & textures.
  - **RDNA2 ISA & tiled shadow shader fixes** (`LarpCity PR #2095` & `PR #2586`): fixes `v_interp_*_f16` `omod`/`clamp`/high-half lowering, bitwise `abs`/`neg`, `v_cvt_rpi_i32_f32` rounding, `image_get_lod`, and puts all 10 tiled shadow + hair shadow shaders into exact `LanePairs` on 32-lane NVIDIA.
  - Full stock global `uav_barrier()` before and after `BuildRaytracingAccelerationStructure`, with `rt_fast_build = off` and experimental copy-queue flags opt-in only.
  - Upstream **LarpCity `v1.2.6-rc.1`** stability fixes: sparse tile unmaps ordered after copy-queue writes (`#2378`), enhanced barrier sync/access validation (`#2389`), Streamline FG reprojection/history resets (`#590`), lock-free readbacks seqlock fix (`#1774`), full block scan when sizing packed RT index buffers (`#2282`), held fence ref safety (`#3033`), and spatial audio COM fallback (`#3179`).
  - Complete `bin\shader-replace\` bundle (86 `.dxil` + 64 `.views` + 5 `.interface`) fixing reflective indoor floors and enabling full host DXR.
- **Opt-in Native Ultrawide & 16:10 Support**: native `2560x1600` / `2880x1800` / `3840x2400` (16:10) and `2560x1080` / `3440x1440` / `3840x1600` (21:9) / `5120x1440` (32:9) presets in F10 → Resolution, `options.ini`, and `play-ultrawide.cmd`, with automatic UI pool sizing, F10 HUD placement/scale, and opt-in `virtual_hud = on`.
- **Opt-in experiments** in `options.ini` / env: `rt_fast_build` (`off`/`tlas`/`dynamic`/`all`), `f16_native`, `interp_high_half`, `LARP_DIRECT_COPY_KB`, `LARP_EARLY_COPY_KICK`.

---

## Quick Start (Release ZIP)

1. **Unzip** `slarpfest-v1.1.0-win64.zip` into its own folder (e.g. `C:\Games\slarpfest\`).
   - *Coming from funk-larp:* copy your saves (`%APPDATA%\funk-larp\data\7952987A\`, or your funk folder's `data\7952987A\`) into `%APPDATA%\slarpfest\data\7952987A\` (or a `data\` folder beside the launchers, which slarpfest then uses). Your `game-dir.txt` can be copied over too.
   - *Upgrading from slarpfest `v1.0.0`:* unzip `slarpfest-v1.1.0-win64-UPDATE.zip` over your folder (it replaces `bin\`), then run **`setup-runtime.cmd`** once to fetch the Atlas tables. Your saves carry over; move `%LOCALAPPDATA%\slarpfest\cache` into `cache\` beside the launchers to keep your shader cache.
   - *Upgrading from funk-larp `v1.0.0` / `v1.1.0` / `v1.2.x`:* **replace your entire `bin\` folder (including `bin\shader-replace\`) and update `options.ini`** so `pipeline_wait_ms = 0`, `pipeline_drop_ms = 0`, `rt_fast_build = off`, and `memory_waterfall = off`. Your saves & shader cache carry over automatically!
2. **Download official runtime DLLs & apply NVIDIA crash fix:** double-click **`setup-runtime.cmd`** (downloads Microsoft-signed D3D12 Agility SDK, SHA-256-verified SDL3, AMD-signed FSR, and NVIDIA-signed DLSS directly from Microsoft / GitHub, and offers to raise NVIDIA's shader heap from 512 MiB to 2048/1024 MiB so you don't hit `exit -2005270523` / `0x887A0005` crashes after the loading screen).
   - *NVIDIA `0x887A0005` (`-2005270523`) crash fix:* if you skipped the prompt during setup or upgraded from an older version, double-click **`fix-nvidia-crash.cmd`** once (sets `bin\larp.exe nv-profile --mb 2048`, or `1024` on 8–10 GB cards). You can also check/change it live in **F10**.
   - *Atlas tables:* `setup-runtime.cmd` also fetches the Atlas Package's map tables (about 14 MB, SHA-256 pinned) into `bin\atlas\`; without them the game runs, and Atlas and Mid-Layer only learn as you play.
   - *Streamline (RTX 40/50 multi-frame generation):* `setup-runtime.cmd` also fetches NVIDIA's signed Streamline SDK into `bin\streamline\`; with `fg_backend = streamline` it is used, otherwise slarpfest uses the built-in NGX DLSS Frame Generation.
3. **Launch:** double-click **`play-1440p.cmd`** (or **`play-1080p.cmd`** / **`play-4k.cmd`** / **`play-ultrawide.cmd`** for 3440×1440, or **`play-series-s.cmd`** on 8–12 GB GPUs). On first launch it will ask for the path to your game folder (`game_scarlett_master.exe`) and save it in `game-dir.txt`.
   - **Cache and logs** stay in this folder: `cache\` (shaders and pipelines, several GB, so unzip to a drive with room) and `logs\` (`play.log`; send it with a bug report). Coming from an earlier slarpfest whose cache was in `%LOCALAPPDATA%\slarpfest\cache`, move that folder's contents into `cache\` to skip the recompile, or set `cache_dir = appdata` in `options.ini`.
   - **Screen tearing without Frame Gen:** set `vsync = on` in `options.ini` (`off` by default for lowest latency with G-SYNC / Frame Gen).
   - **8–12 GB GPUs hitting `0x887A0005`:** use **`play-series-s.cmd`** and set `stream_budget = 2500` in `options.ini`.
   - **Intel i9 (12900K/13900K/14900K) & AMD Ryzen users:** you can use the same `play-1440p.cmd` / `play-1080p.cmd` — `cores = fast` auto-detects your CPU! Dedicated **`play-i9-ryzen.cmd`** and **`play-hybrid-ultra.cmd`** launchers are also included if you want to override placement explicitly.

---

## CPU & GPU Guide

| Your Hardware | Recommended `options.ini` settings |
|---|---|
| **Intel Core Ultra 7/9 (265KF / 285K)** | `cores = hybrid` (or `fast` — auto-selects `hybrid`), `recording_threads = 8` |
| **Intel Core i9 (12900K / 13900K / 14900K)** | `cores = fast` (pins game to 16 P-threads), `recording_threads = 8` (or `5` if testing stock async compute) |
| **AMD Ryzen 7 (5800X3D / 7800X3D / 9800X3D)** | `cores = fast` (auto-runs `free`), `recording_threads = 8` |
| **AMD Ryzen 9 X3D (7950X3D / 9950X3D)** | `cores = fast` (auto-pins game to 3D V-Cache CCD), `recording_threads = 8` |
| **RTX 5070 Ti / 5080 / 5090 / 4080 / 4090 (16 GB+)** | `kept_mips_mb = 2048`, `memory_waterfall = off`, `reflex_sleep = off` |
| **8–12 GB GPUs (RTX 3070 / 4060 / 4070 / RX 6700)** | `kept_mips_mb = 512` (default) |
| **AMD Radeon (RX 6000 / 7000 / 9000)** | `memory_waterfall = off` (default — avoids RX 9070 XT `amdxc64.dll` compile crashes), `dlss_preset = default` (uses FSR automatically) |

### Recommended `settings.ini` for Locked 40 × 2× (80 FPS) on RTX 5070 Ti / 4080+
Edit `%APPDATA%\slarpfest\data\7952987A\settings.ini` (or toggle live in the **F10** menu):
```ini
frame_rate = 40
upscaler = dlss
upscaler_mode = quality
frame_generation = 2x
rt_directional_shadows = default
rt_local_shadows = low
```
*(Keep `rt_directional_shadows` / **Ray-traced sun shadows** on `default` or `low` so backlit hair stays normal instead of glowing. On 32 GB RAM PCs, set your Windows pagefile to **16384–32768 MB** so commit limit reaches ~48 GB+ and Windows never trims active working sets.)*

---

## Building From Source & Verifying Releases

Anyone can inspect the code and compile slarpfest from scratch (Rust 1.94+ / MSVC toolchain):

```powershell
git clone https://github.com/KektJ/slarpfest.git
cd slarpfest
# Portable build (works on any AVX2 Intel/AMD CPU):
$env:RUSTFLAGS = '-C target-cpu=x86-64-v3'
cargo build --release --bin larp
# Or native build tuned for your exact CPU:
$env:RUSTFLAGS = '-C target-cpu=native'
cargo build --release --bin larp
```

Check `SHA256SUMS.txt` on the Releases page to verify every binary and zip before running:
```powershell
Get-FileHash .\bin\larp.exe -Algorithm SHA256
```

### Running a source build in place

`cargo build --release -p larp` makes `target\release\larp.exe` and compiles the replacement shaders into `target\shader-replace\`, which `target\release\larp.exe` finds on its own. The other runtime files are redistributable SDK files that are not in this repository; they come with the **FULL** release package. Copying `larp.exe` into a FULL package's `Larp\bin\` (above) gives it all of them. To run `target\release\larp.exe` where it was built, give it each piece:

| Runtime piece | Where `larp.exe` looks | For `target\release\larp.exe` |
|---|---|---|
| Replacement shaders | `LARP_SHADER_REPLACE`, else `shader-replace\` beside `larp.exe`, else the build tree's `target\shader-replace` | Nothing to do: `target\release\larp.exe` finds `target\shader-replace` on its own (#1897). With a custom `CARGO_TARGET_DIR`, set `LARP_SHADER_REPLACE` to that folder's `shader-replace`. Do not point it at `shaders\replace\`: those are the HLSL sources, and every file there is refused. |
| Agility SDK (D3D12 runtime) | `D3D12\D3D12Core.dll` beside `larp.exe` | Copy the package's `bin\D3D12\` folder to `target\release\D3D12\`, or take `D3D12Core.dll` and `d3d12SDKLayers.dll` from `build\native\bin\x64\` of the NuGet package [`Microsoft.Direct3D.D3D12` 1.620.2](https://www.nuget.org/packages/Microsoft.Direct3D.D3D12/1.620.2) (the version `apps/larp/src/agility.rs` asks for). Without it, larp runs on Windows' own D3D12 runtime, logs `D3D12 runtime: asking Windows for SDK version ... (no D3D12\D3D12Core.dll beside larp.exe)`, and byte-offset buffer views are off. |
| DLSS | `LARP_DLSS_PATH`, else `dlss\` beside `larp.exe` | Copy the package's `bin\dlss\` to `target\release\dlss\`, or set `LARP_DLSS_PATH` to it. |
| FSR | `LARP_FSR_PATH`, else `fsr\` beside `larp.exe` | Copy the package's `bin\fsr\` to `target\release\fsr\`, or set `LARP_FSR_PATH` to it. With neither, FSR is unavailable. |
| SDL3 (pads, optional) | `LARP_SDL_PATH`'s folder, else `SDL3.dll` beside `larp.exe` | Not in the release package. If you want it (Switch Pro, 8BitDo and generic pads), take `SDL3.dll` from an official SDL 3.4.x or newer Windows x64 release, as in [controls-and-input.md §3](docs/controls-and-input.md#3-other-controllers-via-sdl3-switch-pro-8bitdo-generic-bluetoothusb-pads). Put it in `target\release\`, or set `LARP_SDL_PATH` to its folder. A DualSense read through SDL gets no adaptive triggers or light bar effects. Without it, larp's own backend reads XInput pads and DualSense / DualShock 4 pads over HID. By default it reads the PlayStation pads only while no XInput pad is connected. `LARP_DUALSENSE=1` reads both kinds, and `LARP_DUALSENSE=0` reads no PlayStation pad. |

`larp.exe` links the Visual C++ runtime dynamically (it imports `MSVCP140.dll` and `VCRUNTIME140.dll`). Copied to a PC without the [Visual C++ 2015-2022 x64 Redistributable](https://aka.ms/vs/17/release/vc_redist.x64.exe), it will not start, so install that there first.

With no DLSS or FSR folder, nothing answers the title's upscaler and its own path runs; on NVIDIA with `series-s` that path can leave the 3D scene black (#81). Give larp the `dlss\` folder (or `LARP_UPSCALER=dlss` with `LARP_DLSS_PATH`) before reporting a black picture from a source build.

A launch from the repository root, in PowerShell:

```powershell
$env:LARP_DLSS_PATH = 'C:\path\to\dlss'      # folder with nvngx_dlss.dll
$env:LARP_UPSCALER  = 'dlss'
& .\target\release\larp.exe run "C:\path\to\game_scarlett_master.exe" --execute --console series-s
```

See **[CONTRIBUTING.md](CONTRIBUTING.md)** for PR rules, CI checks, and how to join our triage/reviewer team.

---

### Making a release package

`scripts\package-release.ps1 -Version 1.0.0` builds `larp.exe` (portable `x86-64-v3`, its window and log naming the version), compiles the replacement shaders, and writes `dist\slarpfest-v1.0.0-win64.zip` (the whole folder), `dist\slarpfest-v1.0.0-win64-UPDATE.zip` (`bin\` only, over an existing folder), the source at that commit and `SHA256SUMS.txt`. No runtime DLLs are packed: users fetch them with `setup-runtime.cmd`.

---

## License
GNU General Public License v3.0 or later — see [LICENSE](LICENSE) and [CREDITS.md](CREDITS.md). Five replacement shaders (`shaders/replace/` `6d7fe7745ab9c6d8`, `5cf00dc39042edaf`, `6318f669e4f17d65`, `f8425d3c03df62a0`, `398971d1222d8f95`) come from Dagorhir under the GNU Affero General Public License v3.0 (`LICENSE-AGPL-3.0`), which GPL-3.0 section 13 allows combining with; those files keep the AGPL's terms.
