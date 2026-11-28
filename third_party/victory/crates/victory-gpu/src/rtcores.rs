//! Ray tracing on the host's own ray-tracing hardware (`VICTORY_RT_CORES=1`,
//! off by default): what the title asks the console's structure builder
//! for, as the builder's own interface says it. `docs/rt-cores.md` has the
//! findings and the plan.
//!
//! The title does not build its structures with compute programs of its
//! own: it calls the console SDK's builder library (`XboxBvhBuilder.dll`,
//! shipped beside the title), whose interface is the PC's
//! (`D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC` with triangle
//! geometry and instance descriptions), and the library records the 52
//! compute programs we see as "the builder's stages". So every structure
//! the title builds is described to us in the terms host D3D12 builds one
//! from: `victory_hle::modules::bvhbuilder` answers the library's imports,
//! tells this module, and passes the call on to the library.
//!
//! Step 1 (this file so far): the calls are read and counted, and a line
//! every [`EVERY`] seconds says what the title built: bottom levels with
//! their geometry, top levels with their instances, copies, and the
//! pre-built ("dehydrated") structures of the static world it has unpacked.
//! Nothing is built on the host yet.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// Whether the builder's calls are followed (`VICTORY_RT_CORES=1`).
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RT_CORES").is_some_and(|v| v == "1"))
}

/// Seconds between two lines.
const EVERY: u64 = 5;

/// `D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Inputs {
    /// 0 top level, 1 bottom level.
    pub kind: u32,
    pub flags: u32,
    pub count: u32,
    /// 0 an array of descriptions, 1 an array of pointers to them.
    pub layout: u32,
    /// The instances' address (top level), or the geometry descriptions.
    pub descs: u64,
}

/// `D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Build {
    pub dest: u64,
    pub inputs: Inputs,
    pub source: u64,
    pub scratch: u64,
}

/// `D3D12_RAYTRACING_GEOMETRY_DESC` with triangles.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Geometry {
    /// 0 triangles, 1 boxes of procedural primitives.
    pub kind: u32,
    pub flags: u32,
    pub transform: u64,
    pub index_format: u32,
    pub vertex_format: u32,
    pub index_count: u32,
    pub vertex_count: u32,
    pub index_buffer: u64,
    pub vertex_buffer: u64,
    pub vertex_stride: u64,
}

/// `D3D12_RAYTRACING_INSTANCE_DESC`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Instance {
    pub transform: [f32; 12],
    /// The id in the low 24 bits, the mask above.
    pub id_mask: u32,
    /// The hit group contribution in the low 24 bits, the flags above.
    pub hit_flags: u32,
    pub structure: u64,
}

const _: () = assert!(size_of::<Build>() == 48 && size_of::<Geometry>() == 56 && size_of::<Instance>() == 64);

pub const TOP_LEVEL: u32 = 0;
/// `D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE`.
pub const PERFORM_UPDATE: u32 = 0x20;
/// `D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE`.
pub const OPAQUE: u32 = 1;

/// The triangles of one geometry description.
pub fn triangles(g: &Geometry) -> u64 {
    if g.kind != 0 {
        return 0;
    }
    let corners = if g.index_format != 0 && g.index_buffer != 0 { g.index_count } else { g.vertex_count };
    u64::from(corners / 3)
}

/// Whether `build` reads as a build description: the kinds, layouts and
/// flags D3D12 has, and somewhere to build.
pub fn plausible(build: &Build) -> bool {
    build.inputs.kind <= 1
        && build.inputs.layout <= 1
        && build.inputs.flags < 0x100
        && build.inputs.count < 1 << 24
        && build.dest >= 0x1_0000
        && build.dest < 1 << 48
        && build.scratch < 1 << 48
        && build.source < 1 << 48
}

/// The size of one element of the batched build's array (the console SDK's
/// `D3D12XBOX_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_BATCHED_DESC2`: a
/// build description followed by its post-build information and more),
/// worked out from an array of at least two: the smallest multiple of 8
/// from the build description's size on at which every element reads as a
/// build description. The header that says it is not ours to ship.
pub fn stride(bytes: &[u8], count: usize) -> Option<usize> {
    if count < 2 {
        return None;
    }
    (size_of::<Build>()..=256).step_by(8).find(|&stride| {
        (0..count).all(|n| {
            bytes
                .get(n * stride..n * stride + size_of::<Build>())
                // SAFETY: 48 bytes of plain numbers, read unaligned.
                .is_some_and(|b| plausible(&unsafe { std::ptr::read_unaligned(b.as_ptr().cast::<Build>()) }))
        })
    })
}

#[derive(Default)]
struct Counts {
    calls: u64,
    bottom: u64,
    updates: u64,
    geometries: u64,
    triangles: u64,
    not_opaque: u64,
    boxes: u64,
    top: u64,
    instances: u64,
    instances_most: u32,
    masks: HashMap<u32, u64>,
    instance_flags: HashMap<u32, u64>,
    unknown: u64,
    copies: [u64; 5],
    rehydrated: u64,
    rehydrate_calls: u64,
    /// The geometry the title names for the pre-built structures it unpacks.
    rehydrated_geometries: u64,
    rehydrated_triangles: u64,
    rehydrated_unreadable: u64,
    formats: HashMap<(u32, u32, u64), u64>,
    build_flags: HashMap<u32, u64>,
}

struct State {
    since: Instant,
    frame: u64,
    counts: Counts,
    /// The element size of the batched build's array, once known.
    stride: Option<usize>,
    /// Bottom levels by address: their triangles.
    bottoms: HashMap<u64, u64>,
    /// Top levels the title built, by address.
    tops: HashSet<u64>,
    said: u32,
}

fn state() -> &'static Mutex<State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE.get_or_init(|| {
        tracing::info!(
            "ray tracing on the host's hardware (VICTORY_RT_CORES=1): the title's calls of the console's structure builder are followed"
        );
        Mutex::new(State {
            since: Instant::now(),
            frame: crate::frame::current(),
            counts: Counts::default(),
            stride: None,
            bottoms: HashMap::new(),
            tops: HashSet::new(),
            said: 0,
        })
    })
}

/// # Safety
/// `at` is readable for `len` bytes or null.
unsafe fn bytes<'a>(at: u64, len: usize) -> Option<&'a [u8]> {
    if at < 0x1_0000 || at >= 1 << 47 {
        return None;
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, VirtualQuery};
        // Title memory may be gone or guarded (write watches are fine to
        // read): ask before reading what a description names.
        let mut info = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: asks about an address.
        let got = unsafe { VirtualQuery(at as *const _, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) };
        let end = info.BaseAddress as u64 + info.RegionSize as u64;
        if got == 0 || info.State != MEM_COMMIT || info.Protect & 0x101 != 0 || at + len as u64 > end {
            return None;
        }
    }
    // SAFETY: committed and readable, as asked above.
    Some(unsafe { std::slice::from_raw_parts(at as *const u8, len) })
}

/// # Safety
/// As [`bytes`].
unsafe fn read<T: Copy>(at: u64) -> Option<T> {
    // SAFETY: the caller's; plain numbers read unaligned.
    unsafe { bytes(at, size_of::<T>()).map(|b| std::ptr::read_unaligned(b.as_ptr().cast::<T>())) }
}

fn hex(bytes: &[u8]) -> String {
    bytes
        .chunks(4)
        .map(|c| c.iter().rev().map(|b| format!("{b:02x}")).collect::<String>())
        .collect::<Vec<_>>()
        .join(" ")
}

impl State {
    /// # Safety
    /// `build` is a description the title passed.
    unsafe fn build(&mut self, build: &Build) {
        let c = &mut self.counts;
        *c.build_flags.entry(build.inputs.kind << 8 | build.inputs.flags).or_default() += 1;
        if build.inputs.kind == TOP_LEVEL {
            c.top += 1;
            c.instances += u64::from(build.inputs.count);
            c.instances_most = c.instances_most.max(build.inputs.count);
            self.tops.insert(build.dest);
            #[cfg(feature = "diagnostics")]
            dump::line(format_args!(
                "top {:#x} flags {:#x} instances {} at {:#x} layout {} source {:#x} scratch {:#x}",
                build.dest, build.inputs.flags, build.inputs.count, build.inputs.descs, build.inputs.layout, build.source, build.scratch
            ));
            for n in 0..u64::from(build.inputs.count.min(1 << 16)) {
                let at = if build.inputs.layout == 0 {
                    Some(build.inputs.descs + 64 * n)
                } else {
                    // SAFETY: the title's array of pointers.
                    unsafe { read::<u64>(build.inputs.descs + 8 * n) }
                };
                // SAFETY: the title's instance.
                let Some(i) = at.and_then(|at| unsafe { read::<Instance>(at) }) else {
                    continue;
                };
                #[cfg(feature = "diagnostics")]
                if n < 6 {
                    dump::line(format_args!(
                        "  instance {n} id {:#x} mask {:#x} hit {:#x} flags {:#x} structure {:#x} transform {:?}",
                        i.id_mask & 0xff_ffff, i.id_mask >> 24, i.hit_flags & 0xff_ffff, i.hit_flags >> 24, i.structure, i.transform
                    ));
                }
                *c.masks.entry(i.id_mask >> 24).or_default() += 1;
                *c.instance_flags.entry(i.hit_flags >> 24).or_default() += 1;
                if i.structure != 0 && !self.bottoms.contains_key(&i.structure) {
                    c.unknown += 1;
                }
            }
            return;
        }
        c.bottom += 1;
        if build.inputs.flags & PERFORM_UPDATE != 0 {
            c.updates += 1;
        }
        let mut all = 0;
        for n in 0..u64::from(build.inputs.count.min(1 << 12)) {
            let at = if build.inputs.layout == 0 {
                Some(build.inputs.descs + size_of::<Geometry>() as u64 * n)
            } else {
                // SAFETY: the title's array of pointers.
                unsafe { read::<u64>(build.inputs.descs + 8 * n) }
            };
            // SAFETY: the title's geometry description.
            let Some(g) = at.and_then(|at| unsafe { read::<Geometry>(at) }) else {
                continue;
            };
            c.geometries += 1;
            if g.kind != 0 {
                c.boxes += 1;
                continue;
            }
            let t = triangles(&g);
            #[cfg(feature = "diagnostics")]
            dump::line(format_args!(
                "  geometry {n} of {:#x} flags {:#x} triangles {t} index format {} count {} at {:#x} vertex format {} count {} at {:#x} stride {} transform {:#x} ; description {} ; indices {} ; vertices {} ; transform {}",
                build.dest, g.flags, g.index_format, g.index_count, g.index_buffer, g.vertex_format, g.vertex_count, g.vertex_buffer, g.vertex_stride, g.transform,
                // SAFETY: title memory.
                unsafe { dump::raw(at.unwrap_or(0), 56) },
                unsafe { dump::raw(g.index_buffer, 24) },
                unsafe { dump::raw(g.vertex_buffer, 48) },
                unsafe { dump::raw(g.transform, 48) },
            ));
            all += t;
            if g.flags & OPAQUE == 0 {
                c.not_opaque += t;
            }
            *c.formats.entry((g.index_format, g.vertex_format, g.vertex_stride)).or_default() += 1;
        }
        c.triangles += all;
        #[cfg(feature = "diagnostics")]
        dump::line(format_args!(
            "bottom {:#x} flags {:#x} geometries {} triangles {all} source {:#x} scratch {:#x}",
            build.dest, build.inputs.flags, build.inputs.count, build.source, build.scratch
        ));
        self.bottoms.insert(build.dest, all);
    }

    fn line(&mut self) {
        let seconds = self.since.elapsed().as_secs_f64();
        if seconds < EVERY as f64 {
            return;
        }
        let frames = (crate::frame::current() - self.frame).max(1) as f64;
        let c = std::mem::take(&mut self.counts);
        let sorted = |m: &HashMap<u32, u64>| {
            let mut v: Vec<_> = m.iter().map(|(k, n)| (*k, *n)).collect();
            v.sort_by_key(|e| std::cmp::Reverse(e.1));
            v.truncate(6);
            v.iter().map(|(k, n)| format!("{k:#x}: {n}")).collect::<Vec<_>>().join(", ")
        };
        let mut formats: Vec<_> = c.formats.iter().collect();
        formats.sort_by_key(|e| std::cmp::Reverse(*e.1));
        let formats = formats
            .iter()
            .take(4)
            .map(|((index, vertex, stride), n)| format!("index {index} vertex {vertex} stride {stride}: {n}"))
            .collect::<Vec<_>>()
            .join(", ");
        tracing::info!(
            "the title's structure builder, a frame over {frames:.0} frames: {:.1} calls; bottom levels {:.1} built ({:.1} of them updates) of {:.1} geometries and {:.0} triangles ({:.0} not opaque, {:.1} of boxes); top levels {:.2} of {:.0} instances (the most {}), {:.1} of them of structures not seen built; copies {:.1} clone, {:.1} compact, {:.1} other; pre-built structures unpacked {:.2} in {:.2} calls, the title naming {:.1} geometries of {:.0} triangles for them ({} unreadable). Known so far: {} bottom levels, {} top levels. Build flags (kind << 8 | flags): {}. Instance masks: {}. Instance flags: {}. Geometry: {formats}",
            c.calls as f64 / frames,
            c.bottom as f64 / frames,
            c.updates as f64 / frames,
            c.geometries as f64 / frames,
            c.triangles as f64 / frames,
            c.not_opaque as f64 / frames,
            c.boxes as f64 / frames,
            c.top as f64 / frames,
            c.instances as f64 / frames,
            c.instances_most,
            c.unknown as f64 / frames,
            c.copies[0] as f64 / frames,
            c.copies[1] as f64 / frames,
            (c.copies[2] + c.copies[3] + c.copies[4]) as f64 / frames,
            c.rehydrated as f64 / frames,
            c.rehydrate_calls as f64 / frames,
            c.rehydrated_geometries as f64 / frames,
            c.rehydrated_triangles as f64 / frames,
            c.rehydrated_unreadable,
            self.bottoms.len(),
            self.tops.len(),
            sorted(&c.build_flags),
            sorted(&c.masks),
            sorted(&c.instance_flags),
        );
        self.since = Instant::now();
        self.frame = crate::frame::current();
    }
}

/// The title's batched build: `count` elements at `descs` on the list
/// `list`, before the library records it.
///
/// # Safety
/// `descs` is the array the title passed.
pub unsafe fn built(list: usize, count: u32, descs: u64) {
    let mut s = state().lock().unwrap_or_else(|e| e.into_inner());
    s.counts.calls += 1;
    let count = count as usize;
    if s.stride.is_none() && count >= 2 {
        // SAFETY: the title's array; at most what any element size reads.
        let found = (2..=256usize / 8)
            .rev()
            .map(|n| 8 * n * count)
            .find_map(|len| unsafe { bytes(descs, len) })
            .and_then(|b| stride(b, count));
        match found {
            Some(stride) => {
                tracing::info!(stride, count, "the batched build's elements are this many bytes");
                s.stride = Some(stride);
            }
            None if s.said < 8 => {
                s.said += 1;
                tracing::warn!(count, "the batched build's element size is not known from this call");
            }
            None => {}
        }
    }
    if s.said < 4 {
        s.said += 1;
        // SAFETY: the title's array.
        if let Some(b) = unsafe { bytes(descs, 128 * count.min(3)) } {
            tracing::info!(list = format_args!("{list:#x}"), count, "a batched build's first bytes: {}", hex(b));
        }
    }
    let step = s.stride.unwrap_or(size_of::<Build>());
    for n in 0..if s.stride.is_some() { count } else { 1 } {
        // SAFETY: the title's array.
        let Some(build) = (unsafe { read::<Build>(descs + (n * step) as u64) }) else {
            continue;
        };
        if plausible(&build) {
            // SAFETY: the title's description.
            unsafe { s.build(&build) };
        }
    }
    s.line();
}

/// The title's copy of a structure (mode 0 clone, 1 compact, 2 and 3 to and
/// from a serialized form, 4 visualization).
pub fn copied(_list: usize, dest: u64, source: u64, mode: u32) {
    let mut s = state().lock().unwrap_or_else(|e| e.into_inner());
    s.counts.calls += 1;
    s.counts.copies[(mode as usize).min(4)] += 1;
    #[cfg(feature = "diagnostics")]
    dump::line(format_args!("copy {dest:#x} from {source:#x} mode {mode}"));
    if let Some(&triangles) = s.bottoms.get(&source) {
        s.bottoms.insert(dest, triangles);
    }
    if s.tops.contains(&source) {
        s.tops.insert(dest);
    }
    s.line();
}

/// The title's unpacking of `count` pre-built structures.
///
/// # Safety
/// `descs` is the array of build descriptions the title passed, `sizes`
/// what it passed beside it (or null).
pub unsafe fn rehydrated(list: usize, count: u32, descs: u64, sizes: u64) {
    let mut s = state().lock().unwrap_or_else(|e| e.into_inner());
    s.counts.calls += 1;
    s.counts.rehydrate_calls += 1;
    s.counts.rehydrated += u64::from(count);
    if s.said < 8 {
        s.said += 1;
        // SAFETY: the title's arrays.
        let (d, z) = unsafe { (bytes(descs, 48 * (count as usize).min(3)), bytes(sizes, 8 * (count as usize).min(3))) };
        tracing::info!(
            list = format_args!("{list:#x}"),
            count,
            "pre-built structures unpacked, the first descriptions: {} ; beside them: {}",
            d.map(hex).unwrap_or_default(),
            z.map(hex).unwrap_or_default()
        );
    }
    for n in 0..u64::from(count) {
        // SAFETY: the title's array.
        if let Some(build) = unsafe { read::<Build>(descs + 48 * n) } {
            #[cfg(feature = "diagnostics")]
            {
                // SAFETY: the title's array beside the descriptions, and the
                // structure in title memory.
                let beside = unsafe { read::<u64>(sizes + 8 * n) };
                let header = unsafe { read::<[u32; 16]>(build.dest) };
                dump::line(format_args!(
                    "unpack {:#x} kind {} flags {:#x} count {} descs {:#x} source {:#x} scratch {:#x} beside {beside:x?} header {header:x?}",
                    build.dest, build.inputs.kind, build.inputs.flags, build.inputs.count, build.inputs.descs, build.source, build.scratch
                ));
                // SAFETY: title memory.
                unsafe { dump::packed(if build.source != 0 { build.source } else { build.dest }) };
            }
            // The geometry it names for the structure.
            let mut all = 0;
            for g in 0..u64::from(build.inputs.count.min(1 << 12)) {
                let at = if build.inputs.layout == 0 {
                    Some(build.inputs.descs + size_of::<Geometry>() as u64 * g)
                } else {
                    // SAFETY: the title's array of pointers.
                    unsafe { read::<u64>(build.inputs.descs + 8 * g) }
                };
                // SAFETY: the title's geometry description.
                let Some(geometry) = at.and_then(|at| unsafe { read::<Geometry>(at) }) else {
                    s.counts.rehydrated_unreadable += 1;
                    continue;
                };
                s.counts.rehydrated_geometries += 1;
                let t = triangles(&geometry);
                all += t;
                *s.counts
                    .formats
                    .entry((geometry.index_format, geometry.vertex_format, geometry.vertex_stride))
                    .or_default() += 1;
                #[cfg(feature = "diagnostics")]
                dump::line(format_args!(
                    "  geometry {g} of {:#x} kind {} flags {:#x} triangles {t} index format {} count {} at {:#x} vertex format {} count {} at {:#x} stride {} transform {:#x} ; description {} ; indices {} ; vertices {} ; transform {}",
                    build.dest, geometry.kind, geometry.flags, geometry.index_format, geometry.index_count, geometry.index_buffer, geometry.vertex_format, geometry.vertex_count, geometry.vertex_buffer, geometry.vertex_stride, geometry.transform,
                    // SAFETY: title memory.
                    unsafe { dump::raw(at.unwrap_or(0), 56) },
                    unsafe { dump::raw(geometry.index_buffer, 24) },
                    unsafe { dump::raw(geometry.vertex_buffer, 48) },
                    unsafe { dump::raw(geometry.transform, 48) },
                ));
            }
            s.counts.rehydrated_triangles += all;
            s.bottoms.insert(build.dest, all);
        }
    }
    s.line();
}

/// `VICTORY_RT_CORES_DUMP=<folder>` (diagnostics builds): what the title
/// passed, for looking at the structures' formats beside
/// `VICTORY_MEMORY_DUMP`'s arenas: `calls.txt` with one line a structure
/// (the first [`dump::LINES`]) and `packed-<address>.bin` with the bytes
/// title memory holds of the first [`dump::PACKED`] pre-built structures
/// when the title asks for their unpacking. Local investigation only: the
/// files hold the title's data and stay out of the repository.
#[cfg(feature = "diagnostics")]
mod dump {
    use std::io::Write;
    use std::sync::{Mutex, OnceLock};

    pub(super) const LINES: usize = 20_000;
    pub(super) const PACKED: usize = 24;

    fn folder() -> Option<&'static std::path::PathBuf> {
        static FOLDER: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
        FOLDER.get_or_init(|| std::env::var_os("VICTORY_RT_CORES_DUMP").map(Into::into)).as_ref()
    }

    static WRITTEN: Mutex<(usize, usize)> = Mutex::new((0, 0));

    /// `len` bytes of title memory at `at`, as dwords in hex ("-" if they
    /// cannot be read).
    ///
    /// # Safety
    /// Title memory.
    pub(super) unsafe fn raw(at: u64, len: usize) -> String {
        // SAFETY: the caller's.
        unsafe { super::bytes(at, len) }.map_or_else(|| "-".to_owned(), super::hex)
    }

    pub(super) fn line(text: std::fmt::Arguments) {
        let Some(folder) = folder() else { return };
        let mut w = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
        if w.0 >= LINES {
            return;
        }
        w.0 += 1;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(folder.join("calls.txt")) {
            let _ = writeln!(f, "{} {text}", crate::frame::current());
        }
    }

    /// The pre-built structure at `address`, as title memory holds it.
    ///
    /// # Safety
    /// Title memory.
    pub(super) unsafe fn packed(address: u64) {
        let Some(folder) = folder() else { return };
        {
            let mut w = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
            if w.1 >= PACKED {
                return;
            }
            w.1 += 1;
        }
        // SAFETY: the caller's.
        let Some(header) = (unsafe { super::read::<[u32; 2]>(address) }) else { return };
        let len = ((u64::from(header[1]) + 1) * 64).min(8 << 20) as usize;
        // SAFETY: the caller's.
        if let Some(bytes) = unsafe { super::bytes(address, len) } {
            let _ = std::fs::write(folder.join(format!("packed-{address:x}.bin")), bytes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn element(build: &Build, len: usize) -> Vec<u8> {
        let mut out = vec![0u8; len];
        // SAFETY: 48 bytes of plain numbers into at least 48.
        unsafe { std::ptr::write_unaligned(out.as_mut_ptr().cast::<Build>(), *build) };
        // What follows a description in an element: a count and a pointer.
        out[48..52].copy_from_slice(&1u32.to_le_bytes());
        out[56..64].copy_from_slice(&0x1_2345_6000u64.to_le_bytes());
        out
    }

    #[test]
    fn the_element_size_is_found_from_two_elements() {
        let build = Build {
            dest: 0x2_0000_0000,
            inputs: Inputs { kind: 1, flags: 0x4, count: 3, layout: 0, descs: 0x7ff0_0000 },
            source: 0,
            scratch: 0x3_0000_0000,
        };
        for len in [64usize, 72, 80, 96] {
            let mut bytes = element(&build, len);
            bytes.extend(element(&Build { dest: 0x2_0010_0000, ..build }, len));
            bytes.extend(element(&Build { dest: 0x2_0020_0000, ..build }, len));
            assert_eq!(stride(&bytes, 3), Some(len), "elements of {len} bytes");
        }
        assert_eq!(stride(&element(&build, 64), 1), None);
    }

    #[test]
    fn triangles_are_counted_from_indices_when_there_are_any() {
        let mut g = Geometry { vertex_count: 300, ..Default::default() };
        assert_eq!(triangles(&g), 100);
        g.index_format = 57;
        g.index_buffer = 0x1000;
        g.index_count = 30;
        assert_eq!(triangles(&g), 10);
        g.kind = 1;
        assert_eq!(triangles(&g), 0);
    }
}
