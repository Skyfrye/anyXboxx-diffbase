//! Views of host textures checked against the textures they name before
//! the device makes them ([`view_is_legal`], [`uav_is_legal`]).
//!
//! A view D3D12 calls invalid (a first level past the texture's last, more
//! levels or layers than it has, a plane it has not, a dimension of another
//! kind) is not refused by the device in a build without the debug layer:
//! the driver writes some descriptor and the card reads whatever it says.
//! Host copies that begin at a later level than the title's
//! (`crate::resource::held_only`, `crate::resource::mip_skip`) have fewer
//! levels than the title's descriptions count, so every view of one is
//! checked here: one that asks for more than the texture holds is cut to
//! what it holds ("clamped"); one that cannot be cut so (a dimension the
//! texture cannot have) is refused, and its slot reads nothing. Each kind
//! of fault is said once, with the view and the texture, and counted
//! ([`ILLEGAL`]).

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

/// What [`view_is_legal`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Legal {
    /// The view is as D3D12 allows.
    Yes,
    /// It asked for more than the texture holds: cut to what it holds
    /// (the fault named).
    Clamped(&'static str),
    /// It cannot be made of this texture: its slot is made null.
    No(&'static str),
}

/// Since the start: shader views of host textures cut to what their texture
/// holds, shader views refused, unordered access views cut, unordered access
/// views refused, and of all of them those of host copies that begin at a
/// later level than the title's.
pub(crate) static ILLEGAL: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// The texture's planes: two for the depth-stencil families and the
/// two-plane video formats, one for every other format.
fn planes(format: DXGI_FORMAT) -> u32 {
    match format.0 {
        // R32G8X24 and R24G8 families.
        19..=22 | 44..=47 => 2,
        // NV12, P010, P016, 420_OPAQUE, NV11, P208, V208, V408 have two (or
        // more) planes; the views of those name one each.
        103..=106 | 111 | 130..=132 => 2,
        _ => 1,
    }
}

/// The levels and layers of `resource` as views count them.
fn extent(resource: &D3D12_RESOURCE_DESC) -> (u32, u32) {
    let levels = u32::from(resource.MipLevels.max(1));
    let layers = if resource.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
        1
    } else {
        u32::from(resource.DepthOrArraySize.max(1))
    };
    (levels, layers)
}

/// Cuts a view's first level and level count (`u32::MAX`: all from the
/// first) to the `levels` a texture has; the fault, if there was one.
fn clamp_levels(most: &mut u32, count: &mut u32, levels: u32) -> Option<&'static str> {
    let mut fault = None;
    if *most >= levels {
        *most = levels - 1;
        *count = 1;
        return Some("its first level is past the texture's last");
    }
    if *count == 0 {
        *count = u32::MAX;
        fault = Some("it shows no level");
    } else if *count != u32::MAX && u64::from(*most) + u64::from(*count) > u64::from(levels) {
        *count = levels - *most;
        fault = Some("it shows more levels than the texture has");
    }
    fault
}

/// Cuts a view's first layer and layer count (`u32::MAX`: all from the
/// first) to the `layers` a texture has.
fn clamp_layers(first: &mut u32, count: &mut u32, layers: u32) -> Option<&'static str> {
    if *first >= layers {
        *first = 0;
        *count = layers;
        return Some("its first layer is past the texture's last");
    }
    if *count == 0 || *count == u32::MAX || u64::from(*first) + u64::from(*count) > u64::from(layers) {
        let fault = (*count != u32::MAX).then_some("it shows more layers than the texture has");
        *count = layers - *first;
        return fault;
    }
    None
}

/// A view's least level of detail: a finite number, not below 0.
fn clamp_lod(clamp: &mut f32) -> Option<&'static str> {
    if clamp.is_finite() && *clamp >= 0.0 {
        return None;
    }
    *clamp = 0.0;
    Some("its least level of detail is not a number of 0 or more")
}

/// A plane the texture has.
fn clamp_plane(plane: &mut u32, format: DXGI_FORMAT) -> Option<&'static str> {
    if *plane < planes(format) {
        return None;
    }
    *plane = 0;
    Some("it names a plane the texture has not")
}

/// Whether shader view `desc` can be made of a texture of `resource` (its
/// own description, as `GetDesc` gives it), cutting what it asks for to
/// what the texture holds where it can (see the module). Buffer views and
/// views with no texture are not asked about here.
pub(crate) fn view_is_legal(desc: &mut D3D12_SHADER_RESOURCE_VIEW_DESC, resource: &D3D12_RESOURCE_DESC) -> Legal {
    use D3D12_RESOURCE_DIMENSION_TEXTURE1D as R1;
    use D3D12_RESOURCE_DIMENSION_TEXTURE2D as R2;
    use D3D12_RESOURCE_DIMENSION_TEXTURE3D as R3;
    let (levels, layers) = extent(resource);
    let samples = resource.SampleDesc.Count.max(1);
    let dimension = resource.Dimension;
    let mut faults: [Option<&'static str>; 4] = [None; 4];
    // SAFETY (each arm): the member its dimension says.
    match desc.ViewDimension {
        D3D12_SRV_DIMENSION_BUFFER => return Legal::Yes,
        D3D12_SRV_DIMENSION_TEXTURE1D if dimension == R1 => {
            let t = unsafe { &mut desc.Anonymous.Texture1D };
            faults[0] = clamp_levels(&mut t.MostDetailedMip, &mut t.MipLevels, levels);
            faults[1] = clamp_lod(&mut t.ResourceMinLODClamp);
        }
        D3D12_SRV_DIMENSION_TEXTURE1DARRAY if dimension == R1 => {
            let t = unsafe { &mut desc.Anonymous.Texture1DArray };
            faults[0] = clamp_levels(&mut t.MostDetailedMip, &mut t.MipLevels, levels);
            faults[1] = clamp_layers(&mut t.FirstArraySlice, &mut t.ArraySize, layers);
            faults[2] = clamp_lod(&mut t.ResourceMinLODClamp);
        }
        D3D12_SRV_DIMENSION_TEXTURE2D if dimension == R2 && samples == 1 => {
            let t = unsafe { &mut desc.Anonymous.Texture2D };
            faults[0] = clamp_levels(&mut t.MostDetailedMip, &mut t.MipLevels, levels);
            faults[1] = clamp_plane(&mut t.PlaneSlice, resource.Format);
            faults[2] = clamp_lod(&mut t.ResourceMinLODClamp);
        }
        D3D12_SRV_DIMENSION_TEXTURE2DARRAY if dimension == R2 && samples == 1 => {
            let t = unsafe { &mut desc.Anonymous.Texture2DArray };
            faults[0] = clamp_levels(&mut t.MostDetailedMip, &mut t.MipLevels, levels);
            faults[1] = clamp_layers(&mut t.FirstArraySlice, &mut t.ArraySize, layers);
            faults[2] = clamp_plane(&mut t.PlaneSlice, resource.Format);
            faults[3] = clamp_lod(&mut t.ResourceMinLODClamp);
        }
        D3D12_SRV_DIMENSION_TEXTURE2DMS if dimension == R2 && samples > 1 => {}
        D3D12_SRV_DIMENSION_TEXTURE2DMSARRAY if dimension == R2 && samples > 1 => {
            let t = unsafe { &mut desc.Anonymous.Texture2DMSArray };
            faults[0] = clamp_layers(&mut t.FirstArraySlice, &mut t.ArraySize, layers);
        }
        D3D12_SRV_DIMENSION_TEXTURE3D if dimension == R3 => {
            let t = unsafe { &mut desc.Anonymous.Texture3D };
            faults[0] = clamp_levels(&mut t.MostDetailedMip, &mut t.MipLevels, levels);
            faults[1] = clamp_lod(&mut t.ResourceMinLODClamp);
        }
        D3D12_SRV_DIMENSION_TEXTURECUBE if dimension == R2 && samples == 1 => {
            if layers < 6 {
                return Legal::No("a cube view of a texture of fewer than six layers");
            }
            let t = unsafe { &mut desc.Anonymous.TextureCube };
            faults[0] = clamp_levels(&mut t.MostDetailedMip, &mut t.MipLevels, levels);
            faults[1] = clamp_lod(&mut t.ResourceMinLODClamp);
        }
        D3D12_SRV_DIMENSION_TEXTURECUBEARRAY if dimension == R2 && samples == 1 => {
            if layers < 6 {
                return Legal::No("a cube view of a texture of fewer than six layers");
            }
            let t = unsafe { &mut desc.Anonymous.TextureCubeArray };
            faults[0] = clamp_levels(&mut t.MostDetailedMip, &mut t.MipLevels, levels);
            if t.First2DArrayFace >= layers - 5 {
                t.First2DArrayFace = 0;
                faults[1] = Some("its first face leaves no whole cube");
            }
            let cubes = (layers - t.First2DArrayFace) / 6;
            if t.NumCubes == 0 || (t.NumCubes != u32::MAX && t.NumCubes > cubes) {
                t.NumCubes = cubes;
                faults[2] = Some("it shows more cubes than the texture has");
            }
            faults[3] = clamp_lod(&mut t.ResourceMinLODClamp);
        }
        _ => return Legal::No("a view dimension the texture cannot have"),
    }
    faults.into_iter().flatten().next().map_or(Legal::Yes, Legal::Clamped)
}

/// [`view_is_legal`] for an unordered access view: one level (its
/// `MipSlice`), layers, depth slices and a plane the texture has.
pub(crate) fn uav_is_legal(desc: &mut D3D12_UNORDERED_ACCESS_VIEW_DESC, resource: &D3D12_RESOURCE_DESC) -> Legal {
    use D3D12_RESOURCE_DIMENSION_TEXTURE1D as R1;
    use D3D12_RESOURCE_DIMENSION_TEXTURE2D as R2;
    use D3D12_RESOURCE_DIMENSION_TEXTURE3D as R3;
    let (levels, layers) = extent(resource);
    let samples = resource.SampleDesc.Count.max(1);
    let dimension = resource.Dimension;
    let level = |mip: &mut u32| {
        (*mip >= levels).then(|| {
            *mip = levels - 1;
            "its level is past the texture's last"
        })
    };
    let mut faults: [Option<&'static str>; 3] = [None; 3];
    // SAFETY (each arm): the member its dimension says.
    match desc.ViewDimension {
        D3D12_UAV_DIMENSION_BUFFER => return Legal::Yes,
        D3D12_UAV_DIMENSION_TEXTURE1D if dimension == R1 => {
            let t = unsafe { &mut desc.Anonymous.Texture1D };
            faults[0] = level(&mut t.MipSlice);
        }
        D3D12_UAV_DIMENSION_TEXTURE1DARRAY if dimension == R1 => {
            let t = unsafe { &mut desc.Anonymous.Texture1DArray };
            faults[0] = level(&mut t.MipSlice);
            faults[1] = clamp_layers(&mut t.FirstArraySlice, &mut t.ArraySize, layers);
        }
        D3D12_UAV_DIMENSION_TEXTURE2D if dimension == R2 && samples == 1 => {
            let t = unsafe { &mut desc.Anonymous.Texture2D };
            faults[0] = level(&mut t.MipSlice);
            faults[1] = clamp_plane(&mut t.PlaneSlice, resource.Format);
        }
        D3D12_UAV_DIMENSION_TEXTURE2DARRAY if dimension == R2 && samples == 1 => {
            let t = unsafe { &mut desc.Anonymous.Texture2DArray };
            faults[0] = level(&mut t.MipSlice);
            faults[1] = clamp_layers(&mut t.FirstArraySlice, &mut t.ArraySize, layers);
            faults[2] = clamp_plane(&mut t.PlaneSlice, resource.Format);
        }
        D3D12_UAV_DIMENSION_TEXTURE2DMS if dimension == R2 && samples > 1 => {}
        D3D12_UAV_DIMENSION_TEXTURE2DMSARRAY if dimension == R2 && samples > 1 => {
            let t = unsafe { &mut desc.Anonymous.Texture2DMSArray };
            faults[0] = clamp_layers(&mut t.FirstArraySlice, &mut t.ArraySize, layers);
        }
        D3D12_UAV_DIMENSION_TEXTURE3D if dimension == R3 => {
            let t = unsafe { &mut desc.Anonymous.Texture3D };
            faults[0] = level(&mut t.MipSlice);
            let depth = (u32::from(resource.DepthOrArraySize.max(1)) >> t.MipSlice).max(1);
            faults[1] = clamp_layers(&mut t.FirstWSlice, &mut t.WSize, depth);
        }
        _ => return Legal::No("a view dimension the texture cannot have"),
    }
    faults.into_iter().flatten().next().map_or(Legal::Yes, Legal::Clamped)
}

/// Counts a verdict of [`view_is_legal`] or [`uav_is_legal`] other than
/// [`Legal::Yes`] and says the first of each kind (`what`: the view's words
/// as the device takes them; `base`: the level of the title's the host copy
/// begins at). Whether the view may be made (false: refused).
pub(crate) fn note(verdict: Legal, unordered: bool, base: u32, resource: &D3D12_RESOURCE_DESC, what: impl FnOnce() -> String) -> bool {
    let (fault, refused) = match verdict {
        Legal::Yes => return true,
        Legal::Clamped(fault) => (fault, false),
        Legal::No(fault) => (fault, true),
    };
    ILLEGAL[usize::from(unordered) * 2 + usize::from(refused)].fetch_add(1, Relaxed);
    if base > 0 {
        ILLEGAL[4].fetch_add(1, Relaxed);
    }
    static SAID: Mutex<Vec<(&'static str, bool, bool)>> = Mutex::new(Vec::new());
    let key = (fault, unordered, base > 0);
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if !said.contains(&key) && said.len() < 64 {
        said.push(key);
        drop(said);
        tracing::warn!(
            fault,
            unordered,
            refused,
            base,
            width = resource.Width,
            height = resource.Height,
            layers = resource.DepthOrArraySize,
            levels = resource.MipLevels,
            format = resource.Format.0,
            dimension = resource.Dimension.0,
            samples = resource.SampleDesc.Count,
            view = %what(),
            "a view of a host texture that D3D12 does not allow: {}",
            if refused { "refused (its slot reads nothing)" } else { "cut to what the texture holds" }
        );
    }
    !refused
}

/// The words of a shader view description, for [`note`].
pub(crate) fn srv_words(desc: &D3D12_SHADER_RESOURCE_VIEW_DESC) -> String {
    // SAFETY: 40 bytes of plain words.
    let words = unsafe { std::ptr::from_ref(desc).cast::<[u32; 10]>().read_unaligned() };
    format!("{words:?}")
}

/// The words of an unordered access view description, for [`note`].
pub(crate) fn uav_words(desc: &D3D12_UNORDERED_ACCESS_VIEW_DESC) -> String {
    // SAFETY: 40 bytes of plain words.
    let words = unsafe { std::ptr::from_ref(desc).cast::<[u32; 10]>().read_unaligned() };
    format!("{words:?}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texture_2d(width: u64, height: u32, levels: u16, layers: u16, format: DXGI_FORMAT) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: width,
            Height: height,
            DepthOrArraySize: layers,
            MipLevels: levels,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        }
    }

    fn srv_2d(most: u32, levels: u32, clamp: f32) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
        D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_BC7_UNORM,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: most, MipLevels: levels, PlaneSlice: 0, ResourceMinLODClamp: clamp },
            },
        }
    }

    fn levels_of(desc: &D3D12_SHADER_RESOURCE_VIEW_DESC) -> (u32, u32, f32) {
        // SAFETY: the member its dimension says.
        let t = unsafe { desc.Anonymous.Texture2D };
        (t.MostDetailedMip, t.MipLevels, t.ResourceMinLODClamp)
    }

    /// Views inside the texture are left as they are.
    #[test]
    fn views_inside_the_texture_are_legal() {
        let copy = texture_2d(512, 512, 10, 1, DXGI_FORMAT_BC7_UNORM);
        for (most, levels) in [(0, u32::MAX), (0, 10), (3, 7), (9, 1), (9, u32::MAX)] {
            let mut view = srv_2d(most, levels, 0.0);
            assert_eq!(view_is_legal(&mut view, &copy), Legal::Yes, "{most} {levels}");
            assert_eq!(levels_of(&view), (most, levels, 0.0));
        }
    }

    /// A view of a copy with fewer levels than the title's (the title's
    /// level count kept, or a first level past the copy's last) is cut to
    /// the copy's levels, never past them.
    #[test]
    fn views_past_a_copys_levels_are_cut_to_them() {
        // A 1024x1024 BC7 texture of 11 levels, its copy from level 1.
        let copy = texture_2d(512, 512, 10, 1, DXGI_FORMAT_BC7_UNORM);
        let cut = |most, levels, clamp| {
            let mut view = srv_2d(most, levels, clamp);
            let verdict = view_is_legal(&mut view, &copy);
            (verdict, levels_of(&view))
        };
        assert!(matches!(cut(0, 11, 0.0), (Legal::Clamped(_), (0, 10, 0.0))));
        assert!(matches!(cut(4, 7, 0.0), (Legal::Clamped(_), (4, 6, 0.0))));
        assert!(matches!(cut(10, 1, 0.0), (Legal::Clamped(_), (9, 1, 0.0))));
        // A level count that wrapped below zero (u32 arithmetic).
        assert!(matches!(cut(2, u32::MAX - 1, 0.0), (Legal::Clamped(_), (2, 8, 0.0))));
        assert!(matches!(cut(0, 0, 0.0), (Legal::Clamped(_), (0, u32::MAX, 0.0))));
        assert!(matches!(cut(0, u32::MAX, -1.0), (Legal::Clamped(_), (0, u32::MAX, 0.0))));
        assert!(matches!(cut(0, u32::MAX, f32::NAN), (Legal::Clamped(_), (0, u32::MAX, 0.0))));
    }

    /// Dimensions the texture cannot have are refused; layers and planes
    /// it has not are cut.
    #[test]
    fn other_dimensions_layers_and_planes() {
        let copy = texture_2d(512, 512, 10, 1, DXGI_FORMAT_BC7_UNORM);
        let mut cube = srv_2d(0, u32::MAX, 0.0);
        cube.ViewDimension = D3D12_SRV_DIMENSION_TEXTURECUBE;
        assert!(matches!(view_is_legal(&mut cube, &copy), Legal::No(_)));
        let mut volume = srv_2d(0, u32::MAX, 0.0);
        volume.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE3D;
        assert!(matches!(view_is_legal(&mut volume, &copy), Legal::No(_)));
        let mut ms = srv_2d(0, u32::MAX, 0.0);
        ms.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2DMS;
        assert!(matches!(view_is_legal(&mut ms, &copy), Legal::No(_)));
        let mut array = D3D12_SHADER_RESOURCE_VIEW_DESC {
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2DARRAY,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2DArray: D3D12_TEX2D_ARRAY_SRV { MostDetailedMip: 0, MipLevels: 11, FirstArraySlice: 0, ArraySize: 6, PlaneSlice: 1, ResourceMinLODClamp: 0.0 },
            },
            ..srv_2d(0, 0, 0.0)
        };
        assert!(matches!(view_is_legal(&mut array, &copy), Legal::Clamped(_)));
        // SAFETY: the member its dimension says.
        let t = unsafe { array.Anonymous.Texture2DArray };
        assert_eq!((t.MipLevels, t.ArraySize, t.PlaneSlice), (10, 1, 0));
        // The stencil plane of a depth-stencil texture is there.
        let depth = texture_2d(256, 256, 1, 1, DXGI_FORMAT_R24G8_TYPELESS);
        let mut stencil = srv_2d(0, 1, 0.0);
        stencil.Format = DXGI_FORMAT_X24_TYPELESS_G8_UINT;
        stencil.Anonymous.Texture2D.PlaneSlice = 1;
        assert_eq!(view_is_legal(&mut stencil, &depth), Legal::Yes);
        // Cubes of a six-layer texture; more cubes than it has are cut.
        let six = texture_2d(256, 256, 9, 12, DXGI_FORMAT_BC1_UNORM);
        let mut cubes = D3D12_SHADER_RESOURCE_VIEW_DESC {
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURECUBEARRAY,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                TextureCubeArray: D3D12_TEXCUBE_ARRAY_SRV { MostDetailedMip: 0, MipLevels: 9, First2DArrayFace: 6, NumCubes: 2, ResourceMinLODClamp: 0.0 },
            },
            ..srv_2d(0, 0, 0.0)
        };
        assert!(matches!(view_is_legal(&mut cubes, &six), Legal::Clamped(_)));
        // SAFETY: as above.
        assert_eq!(unsafe { cubes.Anonymous.TextureCubeArray.NumCubes }, 1);
    }

    /// Unordered access views: one level the texture has.
    #[test]
    fn unordered_views_name_a_level_the_texture_has() {
        let copy = texture_2d(512, 512, 10, 1, DXGI_FORMAT_R8G8B8A8_UNORM);
        let uav = |mip| D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: mip, PlaneSlice: 0 } },
        };
        assert_eq!(uav_is_legal(&mut uav(9), &copy), Legal::Yes);
        let mut past = uav(10);
        assert!(matches!(uav_is_legal(&mut past, &copy), Legal::Clamped(_)));
        // SAFETY: the member its dimension says.
        assert_eq!(unsafe { past.Anonymous.Texture2D.MipSlice }, 9);
        let mut volume = uav(0);
        volume.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE3D;
        assert!(matches!(uav_is_legal(&mut volume, &copy), Legal::No(_)));
    }
}
