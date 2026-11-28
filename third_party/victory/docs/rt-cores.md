# Ray tracing on the host's RT hardware: findings (2026-11-28)

Branch `nb3/rt-cores`. Scope was cut the same day to the sun shadows
(second half of this file); the first half is what the research on a general
hardware path found, so nobody has to find it again.

## The title's ray tracing today

- Traversal is the title's own compute code around one hardware instruction
  (`image_bvh64_intersect_ray`: one ray against one 64-byte node), emulated in
  DXIL (`victory-shader/src/emit/intersect.rs`, reference `bvh.rs`). The
  structures lie in plain title memory in the console's node format
  (`docs/fork-ray-tracing.md`).
- The structures are built by the console SDK's builder library the title
  ships (`XboxBvhBuilder.dll`), which records 52 compute programs. Those are
  the "builder's stages" dropped by default (`VICTORY_BVH_BUILDER=1` runs
  them).
- The translator writes DXIL itself (SM 6.6, own bitcode writer and container
  hash, no compiler at run time; our own passes use FXC `cs_5_1`). The device
  is made at feature level 12.0 and nothing asks for `ID3D12Device5` or the
  ray-tracing tier yet.

## What is new

1. **The builder is called through the PC's interface.** The title imports
   three recording calls of the library: a batched build (elements of 80
   bytes: a `D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC`, its
   post-build descriptions and 16 more bytes), a copy, and a batch of
   pre-built ("dehydrated") structures to unpack, which also come with full
   geometry descriptions. `VICTORY_RT_CORES=1` answers those three imports
   (`victory-hle/src/modules/bvhbuilder.rs`), counts what they ask
   (`victory-gpu/src/rtcores.rs`) and passes them on. Run rtc1/rtc2d, first
   scene: 5 top levels a frame with about 4,600 instances in all (the
   biggest 3,200), about 110 bottom levels built a frame (some 95 of them
   refits) of 300,000 to 500,000 triangles, 4,000 bottom levels known after
   200 s (1,900 of them unpacked ones).
2. **The geometry is not in PC formats.** Index "format 53" is the title's
   meshlet stream (a header, 16 bytes a meshlet, one dword a triangle with
   three 7-bit meshlet-local indices, then a 16-bit table from local to
   global vertex: worked out from samples, it decodes them all); vertex
   "format 16" with a stride of 8 is a quantized position whose scale is not
   in the description (bounds from 0.07 m to 1,200 m with the same format):
   **not decoded**. Plain cases (16-bit indices, three floats a vertex) are
   about a tenth. Dynamic geometry is mostly meshlet indices over float
   vertices; every unpacked (static) structure has quantized vertices.
3. **Instance masks and flags are in use** (masks 0x01-0x80 by kind of ray,
   flags for no culling, forced opaque and forced non-opaque), so a host
   structure must carry them and the traces' own masks.
4. **With the builder on, today's line does not run**: 0.3 fps and a
   washed-out picture (run rtc1; the submitting thread spends 490 ms a frame
   asking the write watch). The 14 fps of 2026-11-27 (`nb3/rt-off`) are gone
   on this base; not looked into.
5. Ray queries from our writer are a small step: the operations and their
   attributes were read off the SDK's own compiler (`allocateRayQuery` 178,
   `rayQuery_TraceRayInline` 179, `rayQuery_Proceed` 180, the state readers
   184-210, a structure from the heap annotated with kind 16, shader flag bit
   25 / feature bit 0x100000). An untested draft of such a shader is kept
   outside the tree.

## What a hardware path costs (estimate)

Weeks, not days. Host structures need the geometry: either decoders for the
title's two formats (the quantized one is open) or the title's builder
running (item 4) plus a pass that takes triangles out of the console nodes.
Then the traces: the title's 64 trace programs read instance and triangle
nodes by address, so either the console structures must exist as well (and
the walk is only cut short by a host query: one ray query to find the hit,
the title's loop led to it), or every program's walk is replaced. VRAM is a
limit too (the card is at 12.7 of 14.6 GB in the first scene before any host
structure). The gain would be the ray-traced picture at roughly today's
frame rate; it would not raise the frame rate without ray tracing.

A sun-shadow trace alone needs the same host structures of the whole scene
(the static world is the quantized format), so it is not a small first
step.
