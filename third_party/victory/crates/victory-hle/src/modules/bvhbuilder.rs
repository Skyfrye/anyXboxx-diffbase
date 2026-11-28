//! `XboxBvhBuilder.dll`, the console SDK's ray-tracing structure builder
//! that the title ships and calls, listened to when ray tracing on the
//! host's hardware is asked for (`VICTORY_RT_CORES=1`,
//! `victory_gpu::rtcores`).
//!
//! The library's interface is the PC's: build descriptions with triangle
//! geometry and instances. Its three calls that record commands are
//! answered here, told to `victory_gpu::rtcores` and passed on to the
//! title's library, which stays mapped (`HleModule::wraps`) and answers
//! every other import of it itself.

#![allow(non_snake_case)]

use std::ffi::c_void;
use std::sync::OnceLock;

use victory_gpu::rtcores;

use crate::{HleExport, HleModule};

/// The title's library, which is listened to.
const DLL: &str = "xboxbvhbuilder.dll";
const DLLS: [&str; 1] = [DLL];

/// The three exports, by their decorated names (members of the library's
/// one class): a batch of builds, a copy, a batch of pre-built structures
/// to unpack.
const BUILD: &str = "?BuildRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@QEAAXPEAUID3D12GraphicsCommandList6@@IPEBUD3D12XBOX_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_BATCHED_DESC2@@@Z\0";
const COPY: &str = "?CopyRaytracingAccelerationStructure@XboxBvhBuilder@@QEAAXPEAUID3D12GraphicsCommandList4@@_K1W4D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE@@@Z\0";
const REHYDRATE: &str = "?RehydrateRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@QEAAJPEAUID3D12GraphicsCommandList8@@IPEBUD3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC@@PEB_K@Z\0";

type Build = unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *const c_void);
type Copy = unsafe extern "system" fn(*mut c_void, *mut c_void, u64, u64, u32);
type Rehydrate = unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *const c_void, *const u64) -> i32;

/// Whether the library is listened to.
pub fn enabled() -> bool {
    rtcores::enabled()
}

/// The title library's own export `name` (NUL-terminated), once mapped.
fn theirs(name: &'static str) -> Option<usize> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
        let base = crate::runtime::image_named(DLL)?;
        // SAFETY: a mapped title image and a NUL-terminated name.
        unsafe { GetProcAddress(base as *mut c_void, name.as_ptr()) }.map(|f| f as usize)
    }
    #[cfg(not(windows))]
    {
        let _ = name;
        None
    }
}

fn missing(name: &str) {
    static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
        tracing::error!(export = name.trim_end_matches('\0'), "the title's structure builder library lacks an export: its calls are dropped");
    }
}

unsafe extern "system" fn build(this: *mut c_void, list: *mut c_void, count: u32, descs: *const c_void) {
    static THEIRS: OnceLock<Option<usize>> = OnceLock::new();
    // SAFETY: the array the title passed.
    unsafe { rtcores::built(list as usize, count, descs as u64) };
    match *THEIRS.get_or_init(|| theirs(BUILD)) {
        // SAFETY: the library's export of this signature.
        Some(f) => unsafe { std::mem::transmute::<usize, Build>(f)(this, list, count, descs) },
        None => missing(BUILD),
    }
}

unsafe extern "system" fn copy(this: *mut c_void, list: *mut c_void, dest: u64, source: u64, mode: u32) {
    static THEIRS: OnceLock<Option<usize>> = OnceLock::new();
    rtcores::copied(list as usize, dest, source, mode);
    match *THEIRS.get_or_init(|| theirs(COPY)) {
        // SAFETY: the library's export of this signature.
        Some(f) => unsafe { std::mem::transmute::<usize, Copy>(f)(this, list, dest, source, mode) },
        None => missing(COPY),
    }
}

unsafe extern "system" fn rehydrate(
    this: *mut c_void,
    list: *mut c_void,
    count: u32,
    descs: *const c_void,
    sizes: *const u64,
) -> i32 {
    static THEIRS: OnceLock<Option<usize>> = OnceLock::new();
    // SAFETY: the arrays the title passed.
    unsafe { rtcores::rehydrated(list as usize, count, descs as u64, sizes as u64) };
    match *THEIRS.get_or_init(|| theirs(REHYDRATE)) {
        // SAFETY: the library's export of this signature.
        Some(f) => unsafe { std::mem::transmute::<usize, Rehydrate>(f)(this, list, count, descs, sizes) },
        None => {
            missing(REHYDRATE);
            0
        }
    }
}

pub(crate) fn module() -> HleModule {
    let export = |name: &'static str, address: usize| HleExport {
        name: name.trim_end_matches('\0'),
        address,
    };
    HleModule {
        name: NAME,
        dlls: &DLLS,
        exports: vec![
            export(BUILD, build as *const () as usize),
            export(COPY, copy as *const () as usize),
            export(REHYDRATE, rehydrate as *const () as usize),
        ],
    }
}

/// The module's name ([`HleModule::wraps`] knows it by this).
pub(crate) const NAME: &str = "bvhbuilder";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_library_stays_the_titles_and_three_calls_are_ours() {
        let m = module();
        assert!(m.serves("XboxBvhBuilder.dll"));
        assert!(m.wraps());
        assert_eq!(m.exports.len(), 3);
        assert!(m.exports.iter().all(|e| e.name.starts_with('?') && e.name.ends_with("@Z")));
    }
}
