# Mip skip: what to measure

Branch `nb3/mipskip`. Switches: `VICTORY_TEXTURE_MIP_SKIP=<0|1|2>` (0 by default)
and `VICTORY_TEXTURE_MIP_MIN=<px>` (512 by default).

Not run yet. Run it when the PC is free, under the play set's settings (keep
pace.sh and play-nb.sh identical), with the RT mode on.

## Runs

One build, three runs, same save and same walk (VICTORY_KEYS script that
moves the character, not an idle camera), each long enough to pass world
entry plus about two minutes:

| run | env |
| --- | --- |
| A | `VICTORY_TEXTURE_MIP_SKIP=0` (baseline, same as before the branch) |
| B | `VICTORY_TEXTURE_MIP_SKIP=1` |
| C | `VICTORY_TEXTURE_MIP_SKIP=2` |

Optional D: `VICTORY_TEXTURE_MIP_SKIP=1 VICTORY_TEXTURE_MIP_MIN=2048`
(only 2K-and-larger textures).

Banding happens on about half of all runs whatever the settings
(intermittent-banding). Look at several frames of each run before blaming the
switch for it.

The skip does nothing when `VICTORY_HELD_LEVELS=0` or the levels-on-demand mode
(`crate::tiles::wanted()`) is on, because it uses the held-levels path. Check
that run B prints the new log line (below) before reading anything else.

## Log lines to compare (A against B against C)

1. New line (B and C only):
   `textures with their largest levels left out (VICTORY_TEXTURE_MIP_SKIP=N, VICTORY_TEXTURE_MIP_MIN), since the start: X host copies (M MB on the card, W MB of title memory whole), R made again whole for a copy, resolve or outside pass of the title's, V textures kept whole for a view of one level or of blocks as texels`
   - `M / W` should be about 0.25 for skip 1 and about 0.06 for skip 2 (levels
     the views ask for anyway pull it up).
   - High `R` or `V` means the exclusions take back most of the gain. Note
     both numbers.
2. `textures from the first level viewed (VICTORY_HELD_LEVELS=0: whole), since the start: ...`
   - Its copies and MB now count only copies held because of views. Skipped
     copies are counted on line 1 and no longer here, so compare A's numbers
     against B's line 1 plus line 2.
   - `{grown} replaced by one with more levels`: should not grow much in B/C
     compared with A. If it does, a view keeps growing skipped copies back.
3. `video memory as the system counts it, ...: the card's own: budget, in use ...; the PC's shared with the card: in use ...`
   - Dedicated VRAM in use, and shared GPU memory in use. Take the last line
     before the end of the walk, plus the highest value seen.
4. `the system changed the budget of the card's memory ...` (if any appear):
   when they appear and the shared value at that point.
5. `texture refreshes per frame, all threads: {all} ms, ...`: texture refresh
   ms a frame. Compare the median over the walk.
6. `the pass over the heap's views per frame: ... ms textures`: the heap
   texture pass.
7. `memory of textures: ... host copies the title fills: N alive M MB (...), L let go
   ... MB and A made again ... MB since the start; ... the card: U MB in use of a budget of B MB,
   S MB of the PC's memory shared with it in use` (diagnostics build): the
   alive MB should drop by about the line-1 saving. The sweep should let go
   less and make again less in B/C.
8. fps from the `frame=` lines (median and 1% low), measured as in
   card-budgets-double-fps.

## Panel fields (diagnostics build, one capture per run at the same spot)

- `VRAM used/budget GB  SHARED` (dedicated and shared GPU memory)
- `RAM ... GB` (private commit, `PagefileUsage`) and `IN MEMORY` (working set)
- `MB UP ... TEXTURES ...` (texture upload MB a frame)
- `FPS`, `FRAME ... MS`, `SUBMIT BUSY`, `GPU BUSY`

Windows Task Manager (Details, GPU memory columns) can confirm dedicated and
shared GPU memory and commit size, if the panel is off.

## Picture check (do this before any merge: picture-check-before-merge)

Short in-game captures of B and C at the same spots as A:
- Faces, text and UI, decals, terrain, water, foliage up close. Expected
  result: slightly softer close-up surfaces only.
- Look for black or garbage texels, or textures shown at a quarter or half of
  their area. Either would mean a texture read with `Load` slipped past the
  exclusions (see the Load note in `resource.rs` `view_keeps_levels`). Note
  which material it is.
- RT reflections and GI use explicit-level sampling, which lands `skip`
  levels softer (documented at `descriptor/host.rs` `from_base`).
