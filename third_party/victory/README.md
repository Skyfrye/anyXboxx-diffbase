# VIctory on an RX 7900 XTX

## This branch: avatarmanz c9c932c with codec-d/cool_fox merged

The fork below with the later work of codec-d/cool_fox (f4b48ad; what it
found is in `docs/bug-journal.md`). On by default from there: facial
deformation's integer views read through descriptor tables too
(`SLOT_TABLE_STRIDES`, d16 loads and stores only), the shader resource
tracer's per-instruction lane guards at joins, a list's dynamic descriptor
slots given back when it has run on the card (and the card waited for once
before a draw is dropped for want of them), blocking fence waits, and the
bake's own pass looking at pages written since, and since then cool_fox's
synchronous bake as the only way a bake is served (bake uploads in a list of
their own, waited for; `VICTORY_BAKE_SYNC` is gone). Kept this fork's way,
cool_fox's behind a switch, all off: `VICTORY_MOVIE_PLANES=1`, `VICTORY_SCENE_INPUTS=1`,
`VICTORY_RT_RESOLVE=0` / `VICTORY_ACTIVATE_RAYS=0` (those pipelines left out),
`VICTORY_INDIRECT_REST=0`, `VICTORY_DSTORAGE_STAGING_MB=256`, and the earlier
`VICTORY_RESIDENCY=1`. `Play-VIctory.cmd` is cool_fox's Windows launcher with
its RTX settings.

A fork of [VIctory](https://github.com/Marvisak/VIctory), a compatibility layer
that runs an Xbox Series title natively on Windows from files the user supplies.

## The goal

**A stable 30 fps or more without ray tracing, then as high a frame rate and as
low frame times as the PC allows**, on an AMD RX 7900 XTX first and on PCs with
32 GB (later 16 GB) of RAM.

The way there is **porting, not emulating**: patching the title's renderer so it
behaves the way a PC renderer does, rather than having the layer watch and copy
the console's shared memory every frame. Shaders are translated ahead of time
into a versioned store that is kept between builds. Ray tracing stays optional
and off by default. The picture comes after the frame rate: texture pop-in and
lighting that is too bright or too dark when walking indoors are next in line.

**This repository contains no game files, code or assets.** You need your own
copy of the game. It is not affiliated with or endorsed by the game's developer
or publisher.

## Where it stands (2026-11-26)

Tested on one machine only: Windows 11, Intel i9-12900K, 64 GB RAM, Radeon
RX 7900 XTX, ray tracing off.

| | |
|---|---|
| City street, Series S profile, renderer patches 1, 2, 5, 6 and 7 on | about 45 ms a frame (about 22 fps, 44.9 ms in run merge-5) |
| Same, patches 1, 2, 5 and 6 | 45.6 ms, p95 47 ms |
| Same, patches 1, 2 and 5 | 47.3 ms (about 21 fps), p95 49 ms |
| Series X profile, patches 1+2 | about 53 ms (about 19 fps) |
| Same scene before the patches | 57-75 ms (13-17 fps) |
| Shaders the title uses that translate | all of them (25,790 of 25,985; the rest are unused geometry shaders) |
| Memory | about 30 GB of private memory, 10.5 GB of VRAM: **64 GB of RAM recommended** for now |

It started at 280 ms a frame in the same scenes three days earlier. What sets
the frame now is the one thread that submits the title's work to the card
(about 40 ms); the card itself needs about 36 ms and now waits about 7 ms a frame with nothing queued.

### Renderer patches (off by default while they are tested)

| Switch | What it does |
|---|---|
| `VICTORY_PORT_CONSTANTS=1` | The title's 174 MB constants heap is read by the card where the title writes it: no uploads, no fills |
| `VICTORY_PORT_DESCRIPTORS=1` | The title's descriptor-table stores are patched (byte-checked) to report the slots they write, instead of a scan of ~600,000 slots a frame |
| `VICTORY_PORT_CBV=1` | Translated shaders read constant buffers in place as raw bytes (~22,000 fills a frame to none; -4.7 ms) |
| `VICTORY_PORT_GUARD=1` | The write guards' lock is shared by faults and refreshes, with a claim per 64 KiB block; the submission's planning runs beside it (title threads' waits 29 ms to ~2 ms a frame; -2 ms) |
| `VICTORY_PORT_JOURNAL=1` | The heaps' records are asked for at the title's submit, and the journal's notes are split into 64 parts with locks of their own (the submit thread's waits ~5 ms + 1 ms to ~0.3 ms; -1 to -3 ms) |

### Other switches

| Switch | What it does |
|---|---|
| `--console series-s` | The Series S profile: 1080p output, about 5 ms faster, a softer picture |
| `VICTORY_OUTPUT=1920x1080` | The title renders to that output size itself (Series X profile; about 16 ms less card time) |
| `VICTORY_FRAME_INTERVAL_MS=16.667` | Lets the title go above 30 fps (menus and videos reach 60; the game's clock stays right) |
| `VICTORY_AMBIENT_SETTLE` | How fast light settles after walking indoors (on by default, `250,3`; `0` turns it off) |
| `VICTORY_TEXTURE_STORE=1` | Converted textures kept between runs (about 8 ms a frame for now: off) |
| `VICTORY_RAM_LINE=10` | Every 10 s (the default; `0`: never) a log line splits the process's private memory by owner: the title's own commits, our buffers in the PC's memory by heap and by what holds them, host lists, the process heap, and the rest (the driver's own) |
| `VICTORY_SHARE_PRELUDE=1` | A host list's prelude records on the list's own command allocator: about 1,100 allocators fewer in the world, 0.9 MB of the driver's memory each (off by default while it is tested) |
| `VICTORY_RAM_MAP=<s>` | Every that many seconds the address space is walked (0.6-0.9 s, on a thread of its own) and what is committed is logged by kind and by allocation size, with what of it is in memory (off by default) |
| `VICTORY_DLSS=1` | NVIDIA DLSS upscales in place of the title's FidelityFX, which the title is made to use (RTX cards; tested in the first scene on an RTX 5080 with the 310.9.1 DLL, Quality and DLAA with preset M). Needs `VICTORY_DLSS_DLL=<your nvngx_dlss.dll or its folder>` (from a game of yours; never shipped here) and the driver's NGX; without them the title runs as before. `VICTORY_DLSS_MODE=quality` (0.667, default), `balanced`, `performance`, `ultra-performance`, `dlaa`. `VICTORY_DLSS_PRESET=M` picks the model for every mode: by default DLSS 4.5's second-generation transformer (M) where the DLL is 310.5.0 or later, else the DLL's own pick; `L` (the other DLSS 4.5 model), `K` and `J` (DLSS 4), `default` (the DLL's pick) |
| `VICTORY_DLSS_RR=1` | With `VICTORY_DLSS=1`: DLSS ray reconstruction denoises and upscales at the same place, in place of super resolution (off by default; `crates/victory-gpu/src/dlss/rr.rs`). Needs `VICTORY_DLSS_RR_DLL=<your nvngx_dlssd.dll or its folder>` (never shipped here); without it, or when NGX does not run it, super resolution upscales as before. `VICTORY_DLSS_RR_PRESET=D`, `E` or `default`. Its guides: the G-buffer's albedo (`VICTORY_DLSS_RR_ALBEDO=<target index>`, 0; `none`: grey); stand-ins by default for the rest, the title's by switch (`VICTORY_DLSS_RR_GUIDES=title` takes all of them): `VICTORY_DLSS_RR_NORMALS=depth` or `gbuffer[:<i>]` (the G-buffer's octahedral normals, target 1, turned to the view by a per-frame fit), `VICTORY_DLSS_RR_ROUGHNESS=<0-1>` (0.5) or `gbuffer`, `VICTORY_DLSS_RR_SPECULAR=dielectric` or `gbuffer[:<i>]` (reflectance, target 2), `VICTORY_DLSS_RR_CAMERA=standin` or `title` (the projection from the near/far planes and field of view the title gives FidelityFX). `VICTORY_DLSS_RR_SHOW=albedo,normals,specular,roughness,agreement[@<from s>/<slot s>]` draws guides over the picture. The title still denoises its own ray-traced light first; `VICTORY_DLSS_RR_SKIP_DENOISE=1` (or `probes`,`reflections`,`spatial`) leaves those passes idle, a diagnostic: their results then stop changing |

What is known to be wrong:

- Trees, signs and far objects flicker in the distance in some places.
- Lighting is too bright or too dark after walking indoors, until the title has
  run for a while; rooms with little direct light are too dark without `-RayTracing`.
- Textures of what just came into view appear late while the title streams.
- The first run of a new build stutters while the driver makes pipelines
  (`victory warm` makes them ahead).
- Recording a frame in the world makes the title's own watchdog end it.

## How to run it

You need Windows 10/11 x64, a CPU with AVX2, a Direct3D 12 GPU with shader
model 6.6 and mesh shaders, Rust (the toolchain is pinned), the MSVC build
tools, and your own dump of the title.

```powershell
git clone https://github.com/avatarmanz/VIctory-7900XTX
cd VIctory-7900XTX
copy victory.example.toml victory.toml      # then set your paths, outside this folder
cargo build --locked --profile diag -p victory --features diagnostics
scripts\play.ps1 -Exe <path of your copy's executable>
```

`scripts\play.ps1 -Safe` leaves out the newest, faster ways; try it first when
something is wrong. `-RayTracing` turns the title's ray-traced indirect light on.

On a hybrid-graphics PC, the runtime and offline pipeline checks prefer a
high-performance adapter with Shader Model 6.6. The runtime logs its adapter
name, PCI vendor and device IDs, and dedicated VRAM. Set
`VICTORY_D3D12_ADAPTER` to a zero-based DXGI index or part of the adapter's
name to select it explicitly. With the launcher, pass
`-More @{VICTORY_D3D12_ADAPTER='NVIDIA'}`.

Before the first run, ahead of time (both can be stopped and go on later):

```powershell
target\diag\victory.exe shaders <the shader archives>   # every shader translated, minutes
target\diag\victory.exe warm --used                     # pipelines earlier runs drew with, for a new driver or build
```

Commands, debugging switches and upstream's own description:
[docs/README-fxceless.md](docs/README-fxceless.md). Every `VICTORY_...` switch is
described in a comment where it is read.

## What is different here

In short; the reasons and the measurements are in [docs/findings.md](docs/findings.md).

- **List calls are written down, not carried out, on the title's threads**
  (`VICTORY_THIN`): eight threads of ours translate them.
- **Submissions are prepared by a thread of ours and joined**
  (`VICTORY_ASYNC_SUBMIT`, `VICTORY_JOIN_PARTS`), with what can be spread over
  threads spread: refreshes, compares (AVX2), descriptor records, landings.
- **What shaders wrote comes back beside the write guards**, by the dwords that
  changed, on a thread of its own (`VICTORY_RELAY`, `VICTORY_LAND`).
- **Buffer fills that need bytes still on the card are done on the card**
  (`VICTORY_CARD_STEPS`) instead of waiting for it.
- **The title's writes are caught more cheaply**: one view opened at a fault,
  blocks that rest, places in the title's code that look before they write.
- **Textures go up on a copy queue of their own** and a slot shows one only after
  its upload ran, which also ended a device loss that came every 15 minutes or so.
- **Boats float**: textures that shaders write and the title's CPU reads go back
  to title memory (from fxceless and Geckomacabre, on by default here).
- **Frame record and replay** with per-pass times and shader variants compared
  turn by turn ([docs/replay.md](docs/replay.md)).

## Credits

This is a tree of other people's work with more on top. The history is kept, and
commits taken from elsewhere name the commit and its author.

- **[VIctory](https://github.com/Marvisak/VIctory)** by Marvisak and its
  contributors: the loader, the runtime services, the Direct3D 12 back end and
  the shader recompiler.
- **[fxceless/victory-fork](https://github.com/fxceless/victory-fork)**: the fork
  this one started from, and the people whose pull requests it carries.
- **[DexNom/VIctory](https://github.com/DexNom/VIctory)**: ray tracing fixes,
  cube gradients, sparse textures.
- **[Belobug/VIctory-Belobug-AMD](https://github.com/Belobug/VIctory-Belobug-AMD)**:
  the ambient light idea, pipeline workers, and work by romainhedouin.
- **[FQY55kai/ZJOU-VICTORY](https://github.com/FQY55kai/ZJOU-VICTORY)**.
- **[myokex/victory-amd](https://github.com/myokex/victory-amd)**: the guard over
  every view of a page (with Spexivus, joroyt and tightfall), and Joshua Odom's
  reads into title memory.
- **Geckomacabre** and **cxy0072019-sketch**: the texture read-back.
- **[XCL](https://github.com/ivall/xcl)** (GPL-2.0-only) was read for how the same
  title behaves under another layer; no code of it is here.
- This fork's changes were made with [Claude Code](https://claude.com/claude-code).

## License

GPL-3.0-or-later, as VIctory. See [LICENSE](LICENSE); the one file that is not
covered is named in [docs/asset-policy.md](docs/asset-policy.md).
