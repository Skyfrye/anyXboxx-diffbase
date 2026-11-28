# The picture's stability from frame to frame (branch nb3/taa)

Working notes, 2026-11-28. The complaint: the picture "looks like boiled meat
stew": surfaces swim, shimmer, smear or look noisy from one frame to the next.
Machine: RTX 5080, output and render size 2560x1440 (`VICTORY_OUTPUT=2560x1440
VICTORY_RENDER_SCALE=1.0`), the play set, ray-tracing structure builder off.

## How it was looked at

- The window captures of the test harness are 1621x912 of a 2560x1440
  picture: single-pixel faults do not show in them. `VICTORY_POP_BURST=<s>,..`
  (new, diagnostics builds, `popwatch.rs`) saves the frames presented from
  those times on at full size (`full-<ms>-f<frame>.png` in
  `VICTORY_POP_FOLDER`), frames that follow each other.
- One frame recorded and run again (`docs/replay.md`): what a pass has bound
  (`--flow`), its translated code (`--dump`, then `dxc -dumpbin`), the
  textures it writes (`--images --raw`).
- A meter for the banded state: the histogram of a capture's 8-bit levels
  against its own moving average (scratch script `banded.py`): under 0.2 a
  smooth picture, over 0.45 a banded one.

## What the title's frame does at its end (names from the containers)

`CS_TAA2_PrepareFrameStats` and `CS_TAA2_Resolve` (the title's own upscaler,
kind 6, here at scale 1.0: 320x180 groups of 8x8) read the frame's colour
(RGBA16F), the history (RGBA16F), depth, the velocity (RG16F, 2560x1440),
the exposure (1x1) and three R8 masks, and write the picture, the next
history and a mask. The viewports are whole pixels: the jitter is in the
title's projection constants. `PS_CompositeNMB` then takes the picture
through 3D tables (33x33x33 RGBA16F, baked every frame by
`CS_LUT3DBlend4WithTonalAdjustments`, `CS_LUT3DBakeColorGradingAdjustments`,
`CS_LUT3DBlend4WithBaseLayer`, `CS_LUT3DIdentity` x7, and 64x64x64 by
`CS_BakeACESWithGamutCompressLUT_QuasiLogShaper`) into an R10G10B10A2 target;
`PS_CopyDithering` writes the 8-bit picture.

## Findings

### 1. The title's own temporal pass smears what sways (standing still too)

Which upscaler runs: on Series X the title picks its own (kind 6,
`CS_TAA2_Resolve`), not FidelityFX (kind 7, Series S only;
`victory_loader::resolution`). So the default picture is TAA2's.

Standing at the dock with the camera still (run ta1, four frames that follow
each other at 67 s): walls, railings and sky change by 1.6 levels a frame (the
film grain), the far island's trees by 12 to 14, and they are a mush of
diagonal streaks. In the frame recorded at 72 s the colour TAA2 reads is sharp
there, the history it reads is already streaked, and so is what it writes:
the streaks are made by the resolve feeding on its own history. The velocity
it reads is small there (median 0.16 px, 90% under 0.8 px; 0 on walls and
sky), and the far trees' impostors (`VS_OctaWind` and kin) give camera motion
only: their previous position is the same wind-moved position through the
previous view matrix. So nothing upstream is wrong enough to explain it; TAA2
itself drags sway along. Not found: whether the console's TAA2 does the same
at its 2/3 scale, or a translation fault in the resolve (wave32, LDS).

With `VICTORY_DLSS=1 VICTORY_DLSS_MODE=dlaa` the same trees are leaves and
branches, the flag's lettering reads, the water is clean (run tad1, same
second). DLSS takes the same colour, depth, velocity and jitter through the
title's FidelityFX calls, which says those inputs are sound.

### 2. A banded (posterized) picture in about half of the runs

From the world's first frame to the run's end: sky, water and skin in flat
patches with tinted edges, which crawl as things move ("boiled meat"). Also
with the whole play set (runs ta0, ta4), with `VICTORY_JOIN_PARTS` 8 or 1.

What was measured:
- The 8-bit levels of such a picture come in clusters whose spacing is one
  texel of the first 3D table `PS_CompositeNMB` reads (33 texels over about
  21 stops: 0.63 stops, x1.22 in display values), each channel by itself:
  what an unfiltered read of that table gives.
- In a banded run (ta4, recorded at 72 s) the tables are the same smooth
  ramps as in a smooth run (ta1), the two 4096-texel curves too, and the
  composite's R10G10B10A2 target is already banded: the fault is in
  `PS_CompositeNMB`'s lookups, not in what is baked or in `PS_CopyDithering`.
- In a smooth run the translated shader reads the tables with static
  sampler s1, `MIN_MAG_LINEAR_MIP_POINT` in the recorded root signature
  (s0 point, s2 trilinear), and the recorded frame run again is smooth.
- The same shaders are bound in banded and smooth runs; no log line tells
  the two apart (21 of the lead's runs and 4 of these compared).

The cause (fxceless/victory-fork's find, commit 9e907466c and its
`library::with_static_samplers`): the driver keeps static samplers in a table
of its own, gives each a place when the first root signature holding it is
created, and puts the places into the compiled pipeline. Our pipeline workers
reach their root signatures in another order at every start, and the pipeline
library handed this run the composite an earlier run compiled: its place for
s1 named whatever sampler this run put there, a point sampler in the banded
runs.

The remedy (`pipeline/sampler_order.rs`, `library::with_static_samplers`):
- every static sampler met is kept in `static-samplers.txt` beside the
  library, in the order first met, and a root signature of each alone is
  created in that order before the first root signature that has one (and
  before NGX starts), kept for the run: a sampler's place is its line, in
  every run (`VICTORY_SAMPLER_ORDER=0`: as they come);
- pipelines with static samplers stay in our library, under names that hold
  the list's mark (one compiled under other places is never met; one made
  with a sampler new to the list takes the run's own mark and is not used
  again). `VICTORY_LIBRARY_STATIC_SAMPLERS=0` leaves them to the driver's own
  cache instead, as the fork does: right too, but a warmed-up start then made
  1,400 of them one after another, a world at 3.5 fps for its first minute
  and a half (run tap1).

The price, once: the library holds these pipelines under their old names and
the driver's cache under other places, so each is compiled again:
`victory warm --used --again` (3,593 pipelines, 276 s on this PC) before the
first run, or minutes of a black world at 3.7 fps in it (run tao1).

Checked (release build, docks save, the play set, captures every second
from 80 s, each run looked at): four runs in a row after the warm-up, two
with the title's own pass and two with DLAA, all smooth (runs tak1 to tak4:
27, 31, 11 and 11 captures), where about every second run was banded before.
Their starts are as before (23 fps at 80 to 90 s in tak1); pipelines no
earlier run drew with are made in the background once more (some 1,000
waiting at the world's start in tak1), which costs fps in the first runs
(16.5 median on the walk against 18 to 19) until the library has them. A
fifth run with the code as committed and no switch (tal1): 32 captures, all
smooth, 20.1 fps median on the walk.

### 3. Blocks of light along shadow edges

`VICTORY_RT_SHADOW_TRACE=0` did not match the open world's trace,
`CS_TraceShadowRays_Checkerboard`: left out now (commit 3e7352d6). Without it
the large lit patches with stair-step edges are gone; what stays while the
camera moves is a flicker of single tiles along shadow edges (the tiles the
title hands to the tracer keep an older mask). Only real ray tracing, or
making the title's tile classifier hand nothing to the tracer, ends that.

### 4. The title's FidelityFX cannot stand in at 2560x1440

`VICTORY_UPSCALER=7` without DLSS: the title's FidelityFX reports
"Shipping FSR4 configuration mismatch: maxUpscaleSize must be 1920x1080" and
the title divides by its jitter phase count of 0 a minute in (run tad2). Its
FSR is the Series S's fixed 1280x720 to 1920x1080 only. With `VICTORY_DLSS=1`
the same calls go to DLSS, which is why that path works at any size.

## DLAA against the title's own pass

`VICTORY_DLSS=1 VICTORY_DLSS_MODE=dlaa VICTORY_DLSS_DLL=<an nvngx_dlss.dll on
the PC>` (310.9.1, preset M by default), render and output 2560x1440.

- Standing: far trees, the flag's lettering and the water are sharp and hold
  still where TAA2 smears them (above); walls and sky change by the same 1.6
  levels a frame (grain).
- Walking and turning (run tad1, bursts at 74, 80.5, 86, 105 and 111 s): no
  trails behind the character or the palms, hair and face stay sharp against
  the title's motion blur. So jitter and velocity reach DLSS with the right
  sign and scale; nothing was changed there.
- What DLAA does not hide, being sharper: the shadow tiles of finding 3
  (stair-steps on walls beside shadow edges while walking), plants that blink
  (seen as half-transparent reeds), and a blocky edge between the sharp
  character and the motion-blurred background.
- Speed: no cost found. The walk in a release build, 70 to 168 s: median
  19.7 fps with DLAA (run tar1) against 18.1 to 18.8 with TAA2 (the lead's
  runs o0w, k64w); a pair on one build, one after the other: 16.7 with DLAA
  (tak2) and 16.5 with TAA2 (tak1), both with pipelines being made in the
  background. (A pair of diagnostics runs gave 15.5 against 21.0, tad1 and
  tad0: the DLAA one was the first with its path's pipelines.)

The play set's lines for it:

    export VICTORY_DLSS=1 VICTORY_DLSS_MODE=dlaa
    export VICTORY_DLSS_DLL='C:\Program Files (x86)\Steam\steamapps\common\Grand Theft Auto V\nvngx_dlss.dll'
