//! The environment `anyxboxx run` gives VIctory. The tuned set is the one VIctory's own launcher,
//! `third_party/victory/scripts/play.ps1` (avatarmanz/VIctory-7900XTX), plays with;
//! `tests/test_anyxboxx_run.py` compares both.

use std::ffi::OsString;

use super::{Profile, RunArgs};

/// `third_party/victory/scripts/play.ps1`'s settings without `-Safe`, in its order, less
/// `VICTORY_D3D12_DRED=light` (DRED stays opt-in: `--dred`). Measured by avatarmanz on Windows 11 with
/// an RX 7900 XTX (VIctory's README); not measured on NVIDIA with this base. `VICTORY_RELAY=2` also
/// makes stage 3 of the late waits VIctory's default (`VICTORY_LATE_WAIT` unset). Applied unless
/// `--no-tuned-settings`. `VICTORY_CARD_AWAKE=1` keeps any card but NVIDIA's awake: on NVIDIA's the loop
/// halved the drawing queue (`always` keeps them awake all the same).
pub const TUNED: &[(&str, &str)] = &[
    ("VICTORY_TEXTURE_NO_WAIT", "1"),
    ("VICTORY_RELAY", "2"),
    ("VICTORY_WIDE_BACK", "1"),
    ("VICTORY_CARD_REHASH_RUNS", "1"),
    ("VICTORY_JOIN_COPIES", "1"),
    ("VICTORY_INDIRECT_WINDOW", "1"),
    ("VICTORY_RELAY_COPY", "1"),
    ("VICTORY_CARD_STEPS", "2"),
    ("VICTORY_INDIRECT_BATCH", "2"),
    ("VICTORY_MAP_THREADS", "1"),
    ("VICTORY_CARD_AWAKE", "1"),
    ("VICTORY_SHOW_AFTER", "1"),
    ("VICTORY_AMBIENT", "0.8"),
    ("VICTORY_THIN", "1"),
    ("VICTORY_JOIN_PARTS", "8"),
    ("VICTORY_UPLOAD_AHEAD", "1"),
];

/// What Linux (Proton) + AMD (RADV through vkd3d-proton) adds to [`TUNED`], measured on an
/// RX 9070 XT (Fedora 44, Mesa 26.2.7 with `tools/linux/mesa`'s patch, GE-Proton11-12, 2026-11-26).
pub const LINUX_AMD_EXTRA: &[(&str, &str)] = &[
    // Torn relay fetches under Wine broke skinned meshes; the check keeps VICTORY_CARD_STEPS=2 safe.
    ("VICTORY_FETCH_CHECK", "1"),
    // The 500 ms default froze a frame once a second while RADV compiles; the programs the title
    // dispatches once (faces) are made and waited for at creation whatever this says.
    ("VICTORY_PIPELINE_WAIT_MS", "0"),
    // Renderer patch 1 (the constants heap read in place). It checks itself at start and stays off
    // where the card does not see the title's memory in place (RADV without tools/linux/anonless).
    ("VICTORY_PORT_CONSTANTS", "1"),
    // The title asks for 1,245,184 views, more than vkd3d-proton's default cap.
    ("VKD3D_CONFIG", "descriptor_heap"),
];

/// Linux (Proton) + AMD: [`TUNED`] then [`LINUX_AMD_EXTRA`] (a test checks it is exactly that).
/// Kept in sync with `crates/anyxboxx-launcher/profiles.toml` (`linux-amd`).
pub const LINUX_AMD: &[(&str, &str)] = &[
    ("VICTORY_TEXTURE_NO_WAIT", "1"),
    ("VICTORY_RELAY", "2"),
    ("VICTORY_WIDE_BACK", "1"),
    ("VICTORY_CARD_REHASH_RUNS", "1"),
    ("VICTORY_JOIN_COPIES", "1"),
    ("VICTORY_INDIRECT_WINDOW", "1"),
    ("VICTORY_RELAY_COPY", "1"),
    ("VICTORY_CARD_STEPS", "2"),
    ("VICTORY_INDIRECT_BATCH", "2"),
    ("VICTORY_MAP_THREADS", "1"),
    ("VICTORY_CARD_AWAKE", "1"),
    ("VICTORY_SHOW_AFTER", "1"),
    ("VICTORY_AMBIENT", "0.8"),
    ("VICTORY_THIN", "1"),
    ("VICTORY_JOIN_PARTS", "8"),
    ("VICTORY_UPLOAD_AHEAD", "1"),
    ("VICTORY_FETCH_CHECK", "1"),
    ("VICTORY_PIPELINE_WAIT_MS", "0"),
    ("VICTORY_PORT_CONSTANTS", "1"),
    ("VKD3D_CONFIG", "descriptor_heap"),
];

/// What this line adds to [`TUNED`] on NVIDIA (`--profile diffbase`, the launcher's NVIDIA profile):
/// the title's buffers kept on the card with a reservation instead of read by the GPU from the PC's
/// memory (Vice-Tay's card budgets), RAM relief under pressure, Vice-Tay's placed order, and the
/// submitting thread's helpers above normal on their own core with the D3D runtime's background
/// threads on core 0. Measured 2026-11-27 on an RTX 5080, Ryzen 7 9800X3D, 31 GB, first cutscene at
/// 2560x1440 native (`VICTORY_OUTPUT=2560x1440 VICTORY_RENDER_SCALE=1.0`): 9.9 fps over the scene
/// with [`TUNED`] alone, 22.8 with this set.
///
/// Then, the same day: the journal port (the submitting thread's lock waits), card steps that read a
/// copy's source instead of waiting for every flight (`VICTORY_PLACED_SOURCE`), preludes on their
/// list's own allocator (about 1 GB less RAM), no upload over a texture the card wrote (the bake's
/// skin and tattoos), and reflections bounded so eyes are not lit white. (`VICTORY_MOVIE_PLANES` stays out
/// until it copies only planes that changed: it cost the submitting thread 2-3 ms a frame.) (The faster texture records, `VICTORY_COPIED_AT_ONCE` and
/// `VICTORY_TABLED_ORPHANS`, stay out: with them faces turned to black masks in 2 of 6 runs.)
pub const DIFFBASE_EXTRA: &[(&str, &str)] = &[
    ("VICTORY_PLACED_ORDER", "1"),
    ("VICTORY_CARD_RESERVE_BUDGETS", "1"),
    ("VICTORY_CARD_BUFFERS_MB", "1536"),
    ("VICTORY_CARD_WINDOWS_MB", "1024"),
    ("VICTORY_CARD_BUFFERS_MIN_KB", "64"),
    ("VICTORY_RESIDENCY", "1"),
    ("VICTORY_BACKGROUND_CORES", "1"),
    ("VICTORY_LANE_CORE", "1"),
    ("VICTORY_HELPERS_ABOVE", "1"),
    ("VICTORY_PORT_JOURNAL", "1"),
    ("VICTORY_PLACED_SOURCE", "1"),
    ("VICTORY_SHARE_PRELUDE", "1"),
    ("VICTORY_FIRST_UPLOAD_FRONT", "1"),
    ("VICTORY_AMBIENT_SPECULAR", "1.5"),
    // 2026-11-28 (nb3/ports ee79d815), the set played and measured that day on an RTX 5080 at
    // 2560x1440: plants that blinked out for a frame (parts of submissions not joined), descriptor
    // slots that ran out while walking (a recording thread waits for landings alone), the ray-traced
    // sun shadow passes left out without a structure builder (no blocks of light; the open world's
    // checkerboard pass idles by default), movie planes once a frame, textures up to 96% of the
    // card's budget, big copies in 2 MiB pieces on bigger pools, and no memory-by-owner line (it
    // stalled a frame every 10 s). Physical pages in 2 MiB sections need no switch (VICTORY_SECTION_MB,
    // 2 by default): walks 0-2 frames of 150 ms or more where the stalls came in about half of them.
    ("VICTORY_JOIN_PARTS", "1"),
    ("VICTORY_SLOT_WAIT", "1"),
    ("VICTORY_RT_SHADOW_TRACE", "0"),
    ("VICTORY_MOVIE_PLANES", "1"),
    ("VICTORY_TEXTURE_ROOM_PERCENT", "96"),
    ("VICTORY_WIDE_COPY", "1"),
    ("VICTORY_THIN_THREADS", "12"),
    ("VICTORY_UNDER_THREADS", "8"),
    ("VICTORY_LAND_THREADS", "6"),
    ("VICTORY_RAM_LINE", "0"),
];

/// The switches [`DIFFBASE`] leaves out of [`TUNED`]: on NVIDIA the keep-awake loop halved the
/// drawing queue; parts of submissions are not joined (`VICTORY_JOIN_PARTS` 1 in
/// [`DIFFBASE_EXTRA`], not 8).
pub const DIFFBASE_DROPS: &[&str] = &["VICTORY_CARD_AWAKE", "VICTORY_JOIN_PARTS"];

/// This line's NVIDIA set: [`TUNED`] without [`DIFFBASE_DROPS`], then [`DIFFBASE_EXTRA`] (a test
/// checks it is exactly that). Kept in sync with `crates/anyxboxx-launcher/profiles.toml`
/// (`windows-nvidia`).
pub const DIFFBASE: &[(&str, &str)] = &[
    ("VICTORY_TEXTURE_NO_WAIT", "1"),
    ("VICTORY_RELAY", "2"),
    ("VICTORY_WIDE_BACK", "1"),
    ("VICTORY_CARD_REHASH_RUNS", "1"),
    ("VICTORY_JOIN_COPIES", "1"),
    ("VICTORY_INDIRECT_WINDOW", "1"),
    ("VICTORY_RELAY_COPY", "1"),
    ("VICTORY_CARD_STEPS", "2"),
    ("VICTORY_INDIRECT_BATCH", "2"),
    ("VICTORY_MAP_THREADS", "1"),
    ("VICTORY_SHOW_AFTER", "1"),
    ("VICTORY_AMBIENT", "0.8"),
    ("VICTORY_THIN", "1"),
    ("VICTORY_UPLOAD_AHEAD", "1"),
    ("VICTORY_PLACED_ORDER", "1"),
    ("VICTORY_CARD_RESERVE_BUDGETS", "1"),
    ("VICTORY_CARD_BUFFERS_MB", "1536"),
    ("VICTORY_CARD_WINDOWS_MB", "1024"),
    ("VICTORY_CARD_BUFFERS_MIN_KB", "64"),
    ("VICTORY_RESIDENCY", "1"),
    ("VICTORY_BACKGROUND_CORES", "1"),
    ("VICTORY_LANE_CORE", "1"),
    ("VICTORY_HELPERS_ABOVE", "1"),
    ("VICTORY_PORT_JOURNAL", "1"),
    ("VICTORY_PLACED_SOURCE", "1"),
    ("VICTORY_SHARE_PRELUDE", "1"),
    ("VICTORY_FIRST_UPLOAD_FRONT", "1"),
    ("VICTORY_AMBIENT_SPECULAR", "1.5"),
    ("VICTORY_JOIN_PARTS", "1"),
    ("VICTORY_SLOT_WAIT", "1"),
    ("VICTORY_RT_SHADOW_TRACE", "0"),
    ("VICTORY_MOVIE_PLANES", "1"),
    ("VICTORY_TEXTURE_ROOM_PERCENT", "96"),
    ("VICTORY_WIDE_COPY", "1"),
    ("VICTORY_THIN_THREADS", "12"),
    ("VICTORY_UNDER_THREADS", "8"),
    ("VICTORY_LAND_THREADS", "6"),
    ("VICTORY_RAM_LINE", "0"),
];

/// Ray tracing on the host card's own ray-tracing hardware (DXR 1.1), the launcher's default
/// lighting where the card has it (its "RT cores" choice; `--override` each of these for
/// `anyxboxx run`). The title's structure builder calls are followed and built on the host
/// (`VICTORY_RT_CORES`), its ray traces lowered to ray queries against them
/// (`VICTORY_RT_CORES_TRACE`), the title's own compute builder left off (`VICTORY_BVH_BUILDER`),
/// no ambient stand-in (`VICTORY_AMBIENT=0`: the GI and reflection rays now hit the host-built
/// structures through the closest-hit traces, so the title's own GI lights the scene), rays that
/// find nothing missing cleanly instead of bringing back false hits (`VICTORY_BVH_MISS`), copies
/// merged under flights' writes settled where the title's bytes differ (`VICTORY_MERGE_SETTLE=4`:
/// plants and blocks blinked in 11% of the frames with RT on, 3% with it), closest-hit traces on
/// the RT cores (`VICTORY_RT_CORES_HIT=1`) for the four GI and reflection programs that gather
/// what they hit (`VICTORY_RT_CORES_HIT_ONLY`), and each program's own instance masks
/// (`VICTORY_RT_TRACE_MASKS=1`). The sun shadow traces run with the RT cores whatever
/// `VICTORY_RT_SHADOW_TRACE` says short of `off` (the launcher leaves the profile's 0 out with
/// them). Applied over [`DIFFBASE`], which stays the set without ray tracing. The engine's own
/// defaults need no switch here: alpha mode 1, every hit a front face, the hit triangle's real
/// normal, write-combined copy-back skipped from 16 MiB copies, and DLSS Quality with ray
/// reconstruction picked on RTX 40 and later when `VICTORY_DLSS` is unset. The play set of
/// 2026-11-29 (nb3/ports 4f4ceb88).
pub const RT_CORES: &[(&str, &str)] = &[
    ("VICTORY_RT_CORES", "1"),
    ("VICTORY_RT_CORES_TRACE", "1"),
    ("VICTORY_BVH_BUILDER", "0"),
    ("VICTORY_AMBIENT", "0"),
    ("VICTORY_BVH_MISS", "1"),
    ("VICTORY_MERGE_SETTLE", "4"),
    ("VICTORY_RT_CORES_HIT", "1"),
    ("VICTORY_RT_CORES_HIT_ONLY", "ScreenProbes_TraceRays,IrradianceCache_GatherVBuffer,GatherAlphaVBuffer,Primary_GatherVBuffer"),
    ("VICTORY_RT_TRACE_MASKS", "1"),
];

/// Picture first (`--quality`): applied after the tuned set, before `--override`. Draw-data windows
/// stay in the PC's memory (read fresh each frame), fewer buffer copies on the card, a smaller
/// texture staging pool. Not measured on this base.
pub const QUALITY: &[(&str, &str)] = &[
    ("VICTORY_CARD_WINDOWS_MB", "0"),
    ("VICTORY_CARD_BUFFERS_MB", "1024"),
    ("VICTORY_TEXTURE_STAGE_MB", "192"),
];

pub const GAME_DIR: &str = "VICTORY_GAME_DIR";
/// VIctory turns DRED on when the variable is set and not `0` (diagnostics builds): only set when asked.
pub const DRED: &str = "VICTORY_D3D12_DRED";
/// VIctory's scripted keys: `<seconds>:<key>,...`; Enter also presses the first pad's A.
pub const KEYS: &str = "VICTORY_KEYS";
pub const CARD_REHASH: &str = "VICTORY_CARD_REHASH_RUNS";
pub const SKIP_PIPELINES: &str = "VICTORY_SKIP_PIPELINES";
/// `--auto-a`: Enter (A) every [`AUTO_A_EVERY_S`] seconds until [`AUTO_A_FOR_S`] seconds.
pub const AUTO_A_EVERY_S: u32 = 4;
pub const AUTO_A_FOR_S: u32 = 150;

/// The `VICTORY_KEYS` script of `--auto-a`: `4:Enter,8:Enter,...,148:Enter`.
pub fn auto_a_keys() -> String {
    (1..)
        .map(|n| n * AUTO_A_EVERY_S)
        .take_while(|&at| at < AUTO_A_FOR_S)
        .map(|at| format!("{at}:Enter"))
        .collect::<Vec<_>>()
        .join(",")
}

fn pairs(
    table: &'static [(&'static str, &'static str)],
) -> impl Iterator<Item = (String, OsString)> {
    table
        .iter()
        .map(|(k, v)| ((*k).to_string(), OsString::from(*v)))
}

/// The game's environment, in order: the game folder, the profile, `--quality`, `--override`, then
/// the opt-in switches.
pub fn base(args: &RunArgs) -> Vec<(String, OsString)> {
    let mut env = vec![(GAME_DIR.to_string(), args.game_dir.clone().into_os_string())];
    if !args.no_tuned_settings {
        match args.profile {
            Profile::WindowsNvidia => env.extend(pairs(TUNED)),
            Profile::LinuxAmd => env.extend(pairs(LINUX_AMD)),
            Profile::Diffbase => env.extend(pairs(DIFFBASE)),
            Profile::Defaults => {}
        }
    }
    if args.quality {
        env.extend(pairs(QUALITY));
    }
    for (name, value) in &args.overrides {
        env.push((name.clone(), OsString::from(value)));
    }
    if args.auto_a {
        env.push((KEYS.to_string(), OsString::from(auto_a_keys())));
    }
    if args.dred {
        env.push((DRED.to_string(), OsString::from("1")));
    }
    if args.batch_card_rehash {
        env.push((CARD_REHASH.to_string(), OsString::from("1")));
    }
    if let Some(skip) = args.skip_pipelines.as_deref().filter(|s| !s.is_empty()) {
        env.push((SKIP_PIPELINES.to_string(), OsString::from(skip)));
    }
    env
}
