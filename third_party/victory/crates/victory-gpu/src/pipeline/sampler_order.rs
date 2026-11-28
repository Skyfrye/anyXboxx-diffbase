//! Static samplers take their places in the driver's table in one kept
//! order (`VICTORY_SAMPLER_ORDER=0`: as they come, as before).
//!
//! The driver gives each static sampler a place in a table of its own, in
//! the order in which root signatures holding one are first created, and a
//! compiled pipeline carries the places of the samplers it reads. Our
//! pipeline workers create root signatures in another order at every start,
//! and the pipeline library (`super::library`) hands a later run the
//! pipelines an earlier one compiled: their places then name other
//! samplers. Seen in the title's final composite (`PS_CompositeNMB`), whose
//! 3D colour tables are read through its static sampler s1, bilinear: in
//! about half of the runs the tables came out unfiltered, 33 levels a
//! channel, a banded sky and blotched skin from the world's first frame to
//! the run's end, with the same shaders, the same smooth tables and the same
//! root signature as in a smooth run (`docs/taa.md`, runs ta0, ta4 against
//! ta1).
//!
//! So every static sampler met is kept in `static-samplers.txt` beside the
//! pipeline library, in the order first met, and before the first root
//! signature with a static sampler is created a root signature of each
//! listed sampler alone is, in that order, and kept for the run: the places
//! are the same in every run. A sampler met for the first time goes to the
//! end of the list; what was compiled with it in that run may have another
//! place for it in the next (others' root signatures, NGX's for one, may
//! have come between), so such a pipeline's name in the library holds the
//! run's own mark and is not used again. The list has a mark too, part of
//! every such name: a list made anew (the cache folder cleared in part) does
//! not meet pipelines compiled under another.
//!
//! The find and the remedy are fxceless/victory-fork's, commit 9e907466c
//! ("Pipelines: static samplers take their places in the driver's table in
//! one kept order", GPL-3.0-or-later, as this); written here from its
//! description, not from its code.

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;

/// The list's file, beside the pipeline library.
const FILE: &str = "static-samplers.txt";

/// A static sampler as a root signature describes it, in the order of
/// `D3D12_STATIC_SAMPLER_DESC`'s fields (floats as their bits).
type Key = [u32; 13];

pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SAMPLER_ORDER").is_none_or(|v| v != "0"))
}

fn key(s: &D3D12_STATIC_SAMPLER_DESC) -> Key {
    [
        s.Filter.0 as u32,
        s.AddressU.0 as u32,
        s.AddressV.0 as u32,
        s.AddressW.0 as u32,
        s.MipLODBias.to_bits(),
        s.MaxAnisotropy,
        s.ComparisonFunc.0 as u32,
        s.BorderColor.0 as u32,
        s.MinLOD.to_bits(),
        s.MaxLOD.to_bits(),
        s.ShaderRegister,
        s.RegisterSpace,
        s.ShaderVisibility.0 as u32,
    ]
}

fn desc(k: &Key) -> D3D12_STATIC_SAMPLER_DESC {
    D3D12_STATIC_SAMPLER_DESC {
        Filter: D3D12_FILTER(k[0] as i32),
        AddressU: D3D12_TEXTURE_ADDRESS_MODE(k[1] as i32),
        AddressV: D3D12_TEXTURE_ADDRESS_MODE(k[2] as i32),
        AddressW: D3D12_TEXTURE_ADDRESS_MODE(k[3] as i32),
        MipLODBias: f32::from_bits(k[4]),
        MaxAnisotropy: k[5],
        ComparisonFunc: D3D12_COMPARISON_FUNC(k[6] as i32),
        BorderColor: D3D12_STATIC_BORDER_COLOR(k[7] as i32),
        MinLOD: f32::from_bits(k[8]),
        MaxLOD: f32::from_bits(k[9]),
        ShaderRegister: k[10],
        RegisterSpace: k[11],
        ShaderVisibility: D3D12_SHADER_VISIBILITY(k[12] as i32),
    }
}

/// The list as text: `list <mark>`, then a sampler a line, 13 words.
fn text(mark: u64, keys: &[Key]) -> String {
    let mut out = format!("list {mark:016x}\n");
    for k in keys {
        let words: Vec<String> = k.iter().map(|w| format!("{w:x}")).collect();
        out.push_str(&words.join(" "));
        out.push('\n');
    }
    out
}

/// [`text`] read back; `None` if it is not one (the list is then made anew).
fn parse(text: &str) -> Option<(u64, Vec<Key>)> {
    let mut lines = text.lines();
    let mark = u64::from_str_radix(lines.next()?.strip_prefix("list ")?.trim(), 16).ok()?;
    let mut keys = Vec::new();
    for line in lines.filter(|l| !l.trim().is_empty()) {
        let words: Vec<u32> = line.split_whitespace().map(|w| u32::from_str_radix(w, 16).ok()).collect::<Option<_>>()?;
        let k: Key = words.try_into().ok()?;
        if !keys.contains(&k) {
            keys.push(k);
        }
    }
    Some((mark, keys))
}

/// The static samplers of a serialized root signature (a blob with an
/// `RTS0` part, as a shader compiled with a root signature has).
fn of_blob(blob: &[u8]) -> Vec<Key> {
    let word = |at: usize| blob.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let Some(part) = blob.windows(4).position(|w| w == b"RTS0") else {
        return Vec::new();
    };
    // The part's size, then its data: version, parameters and where they
    // are, static samplers and where they are (from the data's start).
    let data = part + 8;
    let (Some(version), Some(count), Some(at)) = (word(data), word(data + 12), word(data + 16)) else {
        return Vec::new();
    };
    // From version 1.2 on a sampler has a word of flags behind it.
    let stride = if version >= 3 { 56 } else { 52 };
    (0..count.min(64) as usize)
        .filter_map(|n| {
            let from = data + at as usize + n * stride;
            let mut k = [0u32; 13];
            for (i, w) in k.iter_mut().enumerate() {
                *w = word(from + 4 * i)?;
            }
            Some(k)
        })
        .collect()
}

/// A root signature of that static sampler alone.
fn alone(device: &ID3D12Device, k: &Key) -> Option<ID3D12RootSignature> {
    let sampler = desc(k);
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: 0,
                pParameters: std::ptr::null(),
                NumStaticSamplers: 1,
                pStaticSamplers: &sampler,
                Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
            },
        },
    };
    // SAFETY: the description points at a live sampler; the blob is read in
    // full before it is released.
    unsafe {
        let mut blob: Option<ID3DBlob> = None;
        D3D12SerializeVersionedRootSignature(&desc, &mut blob, None).ok()?;
        let blob = blob?;
        let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        device.CreateRootSignature(0, bytes).ok()
    }
}

/// A number no other run or list has.
fn fresh() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
    h.write_u32(std::process::id());
    h.finish() | 1
}

struct Order {
    /// The list's mark and this run's.
    list: u64,
    run: u64,
    /// The samplers placed, in their order; the first `listed` at the start.
    keys: Vec<Key>,
    listed: usize,
    /// Their root signatures, kept for the run.
    roots: Vec<ID3D12RootSignature>,
    file: Option<PathBuf>,
}

static ORDER: Mutex<Option<Order>> = Mutex::new(None);

impl Order {
    /// The list read and its samplers placed in its order.
    fn start(device: &ID3D12Device) -> Order {
        let file = super::library::folder().map(|dir| dir.join(FILE));
        let read = file.as_ref().and_then(|f| std::fs::read_to_string(f).ok()).and_then(|t| parse(&t));
        let (list, keys) = read.unwrap_or_else(|| (fresh(), Vec::new()));
        let mut order = Order { list, run: fresh(), keys: Vec::new(), listed: 0, roots: Vec::new(), file };
        for k in &keys {
            // One the host refuses now keeps its line, so that those after
            // it keep theirs; it takes no place, in this run as in any.
            order.roots.extend(alone(device, k));
        }
        order.listed = keys.len();
        order.keys = keys;
        tracing::info!(
            listed = order.listed,
            list = format_args!("{:016x}", order.list),
            "static samplers placed in the kept order before the first root signature that has one (VICTORY_SAMPLER_ORDER=0: as they come)"
        );
        order
    }

    /// `k` placed if it was not; whether it had its place from the start.
    fn place(&mut self, device: &ID3D12Device, k: Key) -> bool {
        if let Some(at) = self.keys.iter().position(|have| *have == k) {
            return at < self.listed;
        }
        // Another process may have added to the list meanwhile (the warm-up
        // makes pipelines in several): what it added behind ours comes
        // first, so that both give those samplers the same places.
        let theirs = self.file.as_ref().and_then(|f| std::fs::read_to_string(f).ok()).and_then(|t| parse(&t));
        if let Some((list, theirs)) = theirs
            && list == self.list
            && theirs.len() > self.keys.len()
            && theirs[..self.keys.len()] == self.keys[..]
        {
            for more in &theirs[self.keys.len()..] {
                self.roots.extend(alone(device, more));
                self.keys.push(*more);
            }
            if self.keys.contains(&k) {
                return false;
            }
        }
        self.roots.extend(alone(device, &k));
        self.keys.push(k);
        if let Some(file) = &self.file {
            let tmp = file.with_extension("tmp");
            let written = std::fs::write(&tmp, text(self.list, &self.keys)).and_then(|()| std::fs::rename(&tmp, file));
            if let Err(error) = written {
                tracing::warn!(%error, "the list of static samplers was not written");
            }
        }
        tracing::info!(samplers = self.keys.len(), "a static sampler met for the first time goes to the end of the kept order");
        false
    }
}

/// `keys` placed. What the names in the pipeline library of pipelines made
/// with them take: nothing without samplers, the list's mark if all had
/// their places from the start, else this run's.
fn placed(device: &ID3D12Device, keys: &[Key]) -> Option<[u8; 8]> {
    if !on() {
        return None;
    }
    let mut order = ORDER.lock().unwrap_or_else(|e| e.into_inner());
    let order = order.get_or_insert_with(|| Order::start(device));
    if keys.is_empty() {
        return None;
    }
    let mut from_start = true;
    for k in keys {
        from_start &= order.place(device, *k);
    }
    Some(if from_start { order.list } else { order.run }.to_le_bytes())
}

/// Before a root signature with `samplers` is created: they take their
/// places ([`placed`]).
pub(crate) fn place(device: &ID3D12Device, samplers: &[D3D12_STATIC_SAMPLER_DESC]) -> Option<[u8; 8]> {
    let keys: Vec<Key> = samplers.iter().map(key).collect();
    placed(device, &keys)
}

/// Before a root signature is created from a serialized one (a pass of
/// ours whose shader holds it): its static samplers take their places.
pub(crate) fn place_blob(device: &ID3D12Device, blob: &[u8]) {
    let _ = placed(device, &of_blob(blob));
}

/// Before anyone else creates root signatures on the device (NGX does):
/// the listed samplers take their places.
pub(crate) fn start(device: &ID3D12Device) {
    let _ = placed(device, &[]);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sampler(filter: i32, register: u32) -> D3D12_STATIC_SAMPLER_DESC {
        D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER(filter),
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            MipLODBias: -0.5,
            MaxAnisotropy: 1,
            ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
            BorderColor: D3D12_STATIC_BORDER_COLOR_OPAQUE_BLACK,
            MinLOD: 0.0,
            MaxLOD: 12.0,
            ShaderRegister: register,
            RegisterSpace: 3,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
        }
    }

    #[test]
    fn the_list_reads_back_as_written_and_a_sampler_as_described() {
        let keys = vec![key(&sampler(0x14, 1)), key(&sampler(0, 0)), key(&sampler(0x15, 2))];
        let written = text(0x1234_5678_9abc_def1, &keys);
        assert_eq!(parse(&written), Some((0x1234_5678_9abc_def1, keys.clone())));
        // A line twice counts once; a line that is not one makes the list none.
        assert_eq!(parse(&format!("{written}{}", written.lines().nth(1).unwrap())).unwrap().1, keys);
        assert_eq!(parse("list 12\n1 2 3\n"), None);
        assert_eq!(parse("1 2 3"), None);
        let back = desc(&keys[0]);
        assert_eq!(key(&back), keys[0]);
        assert_eq!((back.Filter.0, back.MipLODBias, back.MaxLOD, back.ShaderRegister), (0x14, -0.5, 12.0, 1));
    }

    #[test]
    fn a_serialized_root_signature_gives_its_static_samplers() {
        // A part as the serializer lays it out: version 1.1, no parameters,
        // two samplers behind the six header words.
        let samplers = [key(&sampler(0x14, 1)), key(&sampler(0x15, 2))];
        let mut data: Vec<u32> = vec![2, 0, 24, 2, 24, 0];
        data.extend(samplers.iter().flatten());
        let mut blob = b"DXBC....".to_vec();
        blob.extend(b"RTS0");
        blob.extend((data.len() as u32 * 4).to_le_bytes());
        blob.extend(data.iter().flat_map(|w| w.to_le_bytes()));
        assert_eq!(of_blob(&blob), samplers);
        assert!(of_blob(b"no such part").is_empty());
        assert!(of_blob(&blob[..blob.len() - 8]).len() == 1, "a cut blob gives what is whole");
    }
}
