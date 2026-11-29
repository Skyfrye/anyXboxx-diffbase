# AnyXboxX diffbase

**English** · [Français](docs/i18n/README.fr.md)

AnyXboxX diffbase is our own line of [AnyXboxX](https://github.com/LooperSalty/AnyXboxX) and of its graphics engine, [VIctory](https://github.com/Marvisak/VIctory). It runs your own copy of the Xbox Series build 1.0.2.1 of Grand Theft Auto VI on a Windows PC, and it is tuned and measured on an NVIDIA RTX card. It keeps the engine base that upstream AnyXboxX had on 26 November 2026, the "combined base", and adds our performance and picture work on top. Upstream has since moved to another engine base (Vice-Tay, [LooperSalty/AnyXboxX#454](https://github.com/LooperSalty/AnyXboxX/pull/454)). This line diverges from it on purpose and is not sent upstream.

This repository contains no game files, no game code, no keys and no console or SDK files, and it does not explain how to get them. You need your own legally obtained copy of the game.

![The launcher's Home page](docs/images/launcher-home.png)

> [!NOTE]
> **Where we are (2026-11-28).** At native 2560x1440 on an RTX 5080 the first cutscene runs at about 23 fps (median of 5-second windows; 26.5 fps median frame time), and the open world (a save at the docks, walking) at about 19-21 fps. The open world's stall bursts are fixed: frames of half a second to a second, in bursts of 20-40 s, came in about half of the walks. Walks now have 0-2 frames of 150 ms or more. Also fixed today: the banded (posterized) picture in about half of the runs, the boxed sun-shadow edges, plants and trees blinking out for a frame, and the intro video's colour-only frames. DLAA (NVIDIA DLSS at native resolution) replaces the game's own anti-aliasing and its smear on swaying trees if you point the launcher at an `nvngx_dlss.dll` you already have (`tools\Find-Dlss.ps1` finds one). **Ray tracing on the RT cores** is now the launcher's default lighting on cards with DXR 1.1: walking the open world it ran at 19.3 fps median at 2560x1440 native with DLAA on the RTX 5080, and at 15.4 fps with the fix for blinking plants and blocks (`VICTORY_MERGE_SETTLE=4`, part of the RT set: blinking frames 11% -> 3%). **Testers welcome:** see [Testing this build](#testing-this-build).

## Measured gains

Every change behind these numbers, by resource (CPU, GPU, RAM, VRAM), with its switch, its measurement and what was tried and left out: **[docs/performance.md](docs/performance.md)**.

Setup: first cutscene, 2560x1440 native (`VICTORY_OUTPUT=2560x1440`, `VICTORY_RENDER_SCALE=1.0`), Series X profile. RTX 5080, Ryzen 7 9800X3D, 31 GB of RAM, Windows 11. The fps figures come from the game's own frame counter.

| Build | fps over the scene | Median second | Low (10th percentile) |
|---|---|---|---|
| Combined base (VIctory's `play.ps1` set) | 9.9 | 10.4 | 7.6 |
| + card budgets and RAM relief | 20.8 | 22.7 | 16.1 |
| + submission-thread fixes | 22.8 | 26.7 | 18.6 |
| + the evening's set: memory line off the submitting thread, card steps that no longer wait for every flight, picture fixes (this line's set) | 22.0 | 25.2 | 15.0 |

- **GPU work per frame** fell from 82.8 ms to 28.5 ms with the card budgets: the title's buffers stay in the card's memory, with a reservation, instead of being read by the GPU from the PC's memory.
- **Ray tracing on** (`VICTORY_BVH_BUILDER=1`, correct indoor lighting): about 14 fps, up from about 6.
- **Steadier frames**: the memory-by-owner line walked the process heap under its lock on the submitting thread, one 300-460 ms frame every 10 s. It no longer does. In the cell-window shot, frames over 50 ms fell from 11.9% to 5.1%.
- **Scene cuts** still stall for 240-570 ms, and how many land in the measured span varies from run to run: that is what the "fps over the scene" and "Low" columns of the last row show, not the steady shots.
- **Caveats**: each build was measured once, on about 2 minutes of the same cutscene, on one machine. The game caps itself at 30 fps.

**2026-11-28, this line's set** (same machine; the first cutscene from 70 s, and a scripted open-world walk from the docks save; fps from the game's frame counter in 5-second windows, long frames from the frame-time log):

| Run | Median fps | Low window | Frames of 150 ms or more |
|---|---|---|---|
| First cutscene | 23.3 | 19.4 | 2 |
| First cutscene, DLAA | 22.0 | 20.0 | 2 |
| Open-world walk (3 runs) | 19.3-20.8 | 17.3-19.0 | 0-2 per walk |
| Open-world walk, DLAA | 19.0 | 17.8 | 0 |

- **Stall bursts fixed** (`VICTORY_SECTION_MB`, 2 by default): the game's physical memory is now made of 2 MiB sections instead of one 6.1 GiB section. Windows' large-page worker walked every view of that one section under its lock. The game maps it 64 KiB at a time, so there were about 100,000 views, and every page remap waited 30-100 times longer, in bursts. Before the fix about half of the walks had 20-116 frames of 150 ms or more. From Marvisak/VIctory #3177 (kernel trace by RyanCase94).
- **Picture**: static samplers in a kept order (the banded picture, which came from a pipeline cached in another run with another sampler order), the open world's checkerboard sun-shadow trace idle without a ray-tracing structure (boxed shadow edges), submission parts not joined (`VICTORY_JOIN_PARTS=1`: blinking plants), movie planes uploaded once a frame (the intro video).
- **Smaller fixes**: presents shown at once on G-SYNC/FreeSync screens (`VICTORY_TEARING`, on unless `0`), descriptor slots given back after split submissions, a texture copied while the game released it, NaN colours made 0 behind a switch (`VICTORY_NAN_SCRUB=1`, off).

## Requirements

- Windows 10 or 11, 64-bit, with an AVX2 processor.
- A Direct3D 12 graphics card with shader model 6.6 and mesh shaders. **An NVIDIA RTX card is recommended**: this line is tuned and measured on an RTX 5080 (16 GB). On AMD the launcher uses VIctory's own measured set, without this line's additions. The presets for 8 and 12 GB cards are not measured.
- 32 GB of RAM: the game uses about 30 GB. Keep more than 30 GB free on the system drive, because the shader cache grows as you play.
- Your own legally obtained copy of the Xbox Series 1.0.2.1 build: a folder that contains `game_scarlett_master.exe`. It is not provided.
- [Git](https://git-scm.com/), [Rust through rustup](https://rustup.rs/), and Visual Studio 2022 or 2026 Build Tools with the "Desktop development with C++" workload. VIctory is built from source the first time you play.
- Optional, for DLSS/DLAA: an `nvngx_dlss.dll` that you already have from another game (version 310.5 or later for DLSS 4.5's preset M). It is never shipped here. `tools\Find-Dlss.ps1` finds the newest one on your PC and, with `-Apply`, sets it in the launcher.

## Build and run

### With the launcher (recommended)

```powershell
git clone --recurse-submodules https://github.com/Skyfrye/anyXboxx-diffbase.git
cd anyXboxx-diffbase
cargo build --release -p anyxboxx-launcher
.\target\release\anyxboxx-launcher.exe
```

1. **Setup** page: every line must be green or explained (Rust, the Direct3D 12 runtime, the VC++ redistributable, the GPU driver).
2. **Game folder** page: pick the folder that holds `game_scarlett_master.exe`. You can also drop the folder on the window. The launcher only reads it: it never copies or changes the game's files.
3. **Play** page: the picture goes out at your screen's size (the largest of the title's own sizes that fits it). The Display card's **render preset** picks how much of it is rendered before it is upscaled: with DLSS, DLAA (100%), Quality (67%, the default), Balanced (58%), Performance (50%) or Ultra performance (33%); without DLSS, native or the title's two thirds. The card shows the render size. Switch the optional features you want on (see below).
4. **Home**: press **PLAY**. The first time, the launcher builds VIctory (several minutes, once), then starts the game.

The first run is slow while the game's shaders are translated, often well under 1 fps for a while. Judge the speed from the second run. You can also translate them before playing: turn on "Translate the shaders before playing" on the Play page, or use the **Shaders** page.

If a `victory.exe` sits next to `anyxboxx-launcher.exe`, the launcher uses it as it is and builds nothing. `--victory-exe <path>` does the same for a `victory.exe` elsewhere.

### From the command line

```powershell
cargo build --release -p anyxboxx
.\target\release\anyxboxx.exe run --game-dir <game folder> --profile diffbase --override VICTORY_OUTPUT=2560x1440 --override VICTORY_RENDER_SCALE=1.0 --override VICTORY_PANEL=1
```

`--profile diffbase` gives VIctory this line's measured set, the same one the launcher uses on NVIDIA. Without `--profile`, `anyxboxx run` uses VIctory's own `play.ps1` set. `VICTORY_OUTPUT` takes only the title's own sizes: 1280x720, 1664x936, 1920x1080, 2560x1440 and 3840x2160. More options are in [docs/running-gta6.md](docs/running-gta6.md).

For DLAA add `--override VICTORY_DLSS=1 --override VICTORY_DLSS_MODE=dlaa --override VICTORY_DLSS_DLL=<path of an nvngx_dlss.dll>` (`tools\Find-Dlss.ps1` prints the newest one on your PC).

## The launcher

The launcher checks your machine, verifies your game folder, builds or finds `victory.exe`, and starts the game with this line's settings. It does not contain or download any game file. Its pictures were made for this project (see [crates/anyxboxx-launcher/assets](crates/anyxboxx-launcher/assets/README.md)). It uses no art, logo or trademark from the game.

| Feature | Switch | Default | What it does |
|---|---|---|---|
| Stats overlay | `VICTORY_PANEL=1` | on | Frame rate, frame time, memory and textures on the picture. F3 shows or hides it in game. |
| Output size | `VICTORY_OUTPUT` | your screen | The size the game draws at, from the title's own list. |
| Native render | `VICTORY_RENDER_SCALE=1.0` | off | Renders at the output size instead of at two thirds of it. With DLSS on, the DLSS mode sets the render size: Quality (the default) two thirds, DLAA the full size. |
| Lighting | `VICTORY_RT_CORES=1`, `VICTORY_RT_CORES_TRACE=1`, `VICTORY_BVH_BUILDER=0`, `VICTORY_AMBIENT=0`, `VICTORY_BVH_MISS=1`, `VICTORY_MERGE_SETTLE=4`, `VICTORY_RT_CORES_HIT=1`, `VICTORY_RT_CORES_HIT_ONLY=ScreenProbes_TraceRays,IrradianceCache_GatherVBuffer,GatherAlphaVBuffer,Primary_GatherVBuffer`, `VICTORY_RT_TRACE_MASKS=1` | RT cores (DXR 1.1 and 12 GB or more) | Ray tracing on the card's own RT hardware: GI and reflections from closest-hit traces on the RT cores (no ambient stand-in), the sun shadow traces on, and the blinking fix. The set played on 2026-11-29; with the 2026-11-28 set (ambient stand-in, no closest-hit traces) the open-world walk at 2560x1440 native with DLAA on an RTX 5080 ran 15.4 fps median. The other choices are the title's own builder (`VICTORY_BVH_BUILDER=1`, about 14 fps) and off. Other cards run without ray tracing unless you pick it (a card without DXR 1.1 cannot). |
| Natural eyes | `VICTORY_AMBIENT_SPECULAR=1.5` | on | Bounds the reflections, so eyes look natural. Not used with the title's builder. |
| Skin confetti fix | `VICTORY_FIRST_UPLOAD_FRONT=1` | on | Fix for the coloured specks that sometimes appear on skin. |
| NVIDIA DLSS | `VICTORY_DLSS=1`, `VICTORY_DLSS_DLL`, `VICTORY_DLSS_MODE`, `VICTORY_DLSS_RR=1`, `VICTORY_DLSS_RR_DLL` | on when a model is found (RTX 40 and later) | DLSS upscales in place of the title's FidelityFX, with ray reconstruction (on by default) when an `nvngx_dlssd.dll` is found beside the DLSS model, in a game folder or in `%LOCALAPPDATA%\victory\dlss`. Needs your own `nvngx_dlss.dll` (and `nvngx_dlssd.dll` for ray reconstruction). Cards before the RTX 40 series and other vendors' keep the title's upscaler, as the engine picks it; DLSS off says `VICTORY_DLSS=0`. |

![The launcher's Play page](docs/images/launcher-play.png)

The Play page also has presets for 12 GB and 8 GB cards (not measured), the window mode, the keyboard layout, NVIDIA Smooth Motion (NVIDIA cards only), and an Advanced panel where any `VICTORY_*` value can be overridden.

`anyxboxx-launcher.exe --print-env <file>` writes the environment that Play would give the game with your saved settings, without starting anything. `--play` starts the game as soon as the game folder check passes.

**Scaled to your PC**: the NVIDIA set was tuned on a 16 GB card and a processor with 16 logical threads. On other machines the launcher scales part of it from what it detects, and keeps the set's own values at 16 GB and 16 threads and above:

- card reservations: `VICTORY_CARD_BUFFERS_MB` and `VICTORY_CARD_WINDOWS_MB`, 1536 and 1024 at 16 GB, down in a line to 512 and 384 at 8 GB (12 GB: 1024 and 704);
- `VICTORY_TEXTURE_ROOM_PERCENT`: 96 at 16 GB, 90 between 12 and 16 GB, 85 at 12 GB or less;
- workers: `VICTORY_THIN_THREADS`, `VICTORY_UNDER_THREADS`, `VICTORY_LAND_THREADS`, 12, 8 and 6 at 16 threads (12 threads: 8, 6 and 4), never more than the threads less 2;
- the lighting: ray tracing on the RT cores is the default only with DXR 1.1 and 12 GB or more; otherwise it is off unless you pick it.

A card preset (8 GB, 12 GB) and the Advanced panel still win over these values. The launcher's log shows the hardware it read and the values it chose (`== hardware: ...; scaled: ... ==`), and so does `--print-env`.

**Logs**: each game run writes `logs\game-<time>.log` next to the launcher. The log starts with the command and every VIctory setting used. If that folder cannot be written, the log goes to `%LOCALAPPDATA%\AnyXboxX-diffbase\logs` instead. The launcher's settings are kept in `%LOCALAPPDATA%\AnyXboxX-diffbase\launcher\settings.toml`. The full guide is in [docs/launcher.md](docs/launcher.md).

### Controls

- **Move**: W A S D (Z Q S D on AZERTY, by key position). **Look**: the mouse, or I J K L.
- **Mouse**: click the picture to take the mouse. It then turns the camera, the left button is the right trigger and the right button is the left trigger. F9 takes the mouse or lets it go, and switching to another window lets it go.
- **F3**: shows or hides the stats overlay.
- Confirm: Enter. Back: Backspace. Menu: Esc. A gamepad works too.
- **PC key icons** (Features card, off by default): the game's controller buttons drawn as keyboard keys and the mouse ([neverresetbr/iconicpink-blue](https://github.com/neverresetbr/iconicpink-blue)). They are made once from your own `data.rpf` (only read) into `%LOCALAPPDATA%\AnyXboxX-diffbase\pc-icons`, and the game reads them in place of the originals; your game folder is never changed. With them on, the keys follow the icons: A Shift, B R, X Space, Y F, bumpers Tab and Q, triggers the mouse buttons, stick clicks Ctrl and C, Menu Esc, View V, the D-pad on the arrows (Enter and Backspace still confirm and go back).

## What differs from upstream AnyXboxX

| | Upstream AnyXboxX | This line |
|---|---|---|
| Engine base | Vice-Tay ([LooperSalty/AnyXboxX#454](https://github.com/LooperSalty/AnyXboxX/pull/454)) | The combined base of 26 November, plus our work |
| Tuned on | AMD (RX 7900 XTX on Windows, RX 9070 XT on Linux) | NVIDIA (RTX 5080) |
| NVIDIA settings | VIctory's `play.ps1` set, not measured on NVIDIA | Measured set: card budgets, RAM relief, submission-thread switches, the picture fixes (skin, eyes), no `VICTORY_CARD_AWAKE` |
| Output size | The console's 3840x2160, rendered at two thirds | The screen's size, rendered at native size |
| DLSS | No | Yes, experimental (`VICTORY_DLSS=1`) |
| Stats overlay | Diagnostics builds only | Release builds too (F3) |
| Launcher | Profiles and presets | Our profile, an output size, the optional features above, logs next to it, original art |

### Lineage of the engine

The engine is `third_party/victory`:

- **Combined base**: [avatarmanz/VIctory-7900XTX](https://github.com/avatarmanz/VIctory-7900XTX) `c9c932c` merged with [codec-d/cool_fox](https://github.com/codec-d/cool_fox) `f4b48ad`, plus upstream AnyXboxX's fixes.
- **Round 1**: list translation brought from 27–38 µs to 4 µs a call on NVIDIA.
- **Round 2**: settles, GPU overhead, mouse input, stability, and review fixes.
- **Vice-Tay ports**: card budgets with a reservation, RAM relief under memory pressure, and BC7 decode fixes.
- **Fixes**: the bake stamp, and the submission thread (helpers above normal, a core of its own, the D3D runtime's background threads on the first cores).
- **Ray tracing**: pages that will never arrive no longer slow the structure walks.
- **Picture**: the reflection bound (`VICTORY_AMBIENT_SPECULAR`), the skin confetti fix (`VICTORY_FIRST_UPLOAD_FRONT`), light tiles in rows on NVIDIA (no blocks or stripes of light).
- **Hitches**: card steps read a copy's source instead of waiting for every flight (`VICTORY_PLACED_SOURCE`), and the memory line no longer locks the process heap.
- **Additions**: NVIDIA DLSS (`VICTORY_DLSS=1`), and the stats overlay in release builds.

Every source and its author is credited in [THIRD_PARTY.md](THIRD_PARTY.md).

## Testing this build

**Easiest (no build tools):** download `AnyXboxX-diffbase-2026-11-28.zip` from the [latest release](https://github.com/Skyfrye/anyXboxx-diffbase/releases/latest), extract it anywhere, and run `anyxboxx-launcher.exe`. The zip holds the launcher and the engine (`victory.exe`) built from this commit, so nothing is compiled on your PC.

1. In the launcher, pick your game folder (the one with `game_scarlett_master.exe`) and press Play. On NVIDIA it uses this line's measured set. On a card with DXR 1.1 and 12 GB or more the lighting is ray tracing on the RT cores; the Features card on the Play page switches it to the title's builder or off. For an 8 or 12 GB card, pick the matching card preset on the Play page; those presets are not measured yet.
2. DLSS (Quality: two thirds of the output size, brought up by DLSS) with ray reconstruction turns itself on: on an NVIDIA RTX 40 card or later, the first start looks for an `nvngx_dlss.dll` and an `nvngx_dlssd.dll` that PC games installed (`%LOCALAPPDATA%\victory\dlss`, Steam, Epic, Xbox app, EA, GOG, Ubisoft, Battle.net) and uses the newest of each. If none is found, the game's own anti-aliasing runs. You can change or turn it off in the launcher's features. `tools\Find-Dlss.ps1` does the same from a terminal.
3. The first start translates the shaders (about 1-2 minutes with 16 threads) before the game starts, and the first sessions build pipelines, so the first minutes of each new place may stutter once.
4. Play the first cutscene and walk around the open world. Please report, with your GPU, VRAM, RAM and the game's logs (the `logs` folder next to the launcher, else `%LOCALAPPDATA%\AnyXboxX-diffbase\logs`):
   - stalls of half a second or more, and when they come;
   - picture faults: black or masked faces, banding, boxed shadows, blinking plants, textures that swap or come late;
   - the fps the overlay (F3) shows in the cutscene and in the open world.

From source: start the launcher as in [Build and run](#build-and-run); it builds VIctory the first time.

## Known issues

- Plants and blocks of the open world sometimes blink (in about 3% of the frames with RT on, down from 11%).
- Some textures are black.
- Reflections and GI are not on the RT cores yet: only the sun-shadow traces use them.
- Textures sometimes swap to another image, or show noise, for a single frame, and some appear late (pop-in), most in the open world when the card's memory is full.
- Scene cuts in the first cutscene can stall while their pipelines are made, mostly in the first runs.
- Faces have turned to black masks in a few runs; not seen with this set's switches, still watched.
- Shadow edges can flicker by a tile while the camera moves (the sun-shadow tiles without ray tracing).
- The game caps itself at 30 fps.
- The game uses about 30 GB of RAM: with 32 GB, close other programs.
- The first run, and the first after an update of the translator, is slow while the shaders are translated.
- DLSS needs your own `nvngx_dlss.dll`; it is never shipped here.

## Repository checks

| Check | Status |
|---|---|
| 1900+ automated tests | ✅ |
| English and French READMEs kept in sync (rows, images, test count) | ✅ |

```powershell
py -3.12 -m venv .venv
.\.venv\Scripts\python.exe -m pip install -r requirements.txt -r requirements-dev.txt
.\.venv\Scripts\python.exe -m pytest
cargo test --release -p anyxboxx -p anyxboxx-launcher
```

The tests that need the C++ runtime are skipped when it is not built. GPU tests need `dxc` and the GPU runner; without a GPU they use WARP. The layout of the repository and its rules are in [AGENTS.md](AGENTS.md).

## License

This line is distributed under the [GNU GPL 3.0 or later](LICENSE), like upstream AnyXboxX and VIctory. Third-party parts keep their own licence, and every source is credited in [THIRD_PARTY.md](THIRD_PARTY.md).

DLSS support is code we wrote from the public declarations of NVIDIA's DLSS SDK. No NVIDIA file is copied, linked or shipped, and the DLSS model (`nvngx_dlss.dll`) comes from you. Whether this use fits the GPL has not been checked by a lawyer.
