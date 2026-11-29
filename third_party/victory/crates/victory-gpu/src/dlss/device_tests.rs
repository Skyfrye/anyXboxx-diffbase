//! DLSS on the card, on frames of ours. Ignored by default: it needs an
//! NVIDIA RTX card, its driver's NGX runtime and a DLSS model of the user's:
//!
//! ```text
//! VICTORY_DLSS_DLL=<folder or nvngx_dlss.dll> cargo test -p victory-gpu --lib dlss -- --ignored
//! ```
//!
//! (`VICTORY_DLSS_PRESET` picks the model as in the game.) With
//! `VICTORY_DLSS_RR_DLL=<folder or nvngx_dlssd.dll>` as well, ray
//! reconstruction's tests run too (`ray_reconstruction_*`).
//!
//! Without the model it says why and passes; with it, NGX must start, make
//! the feature and upscale.

use super::*;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

/// `setup` with ray reconstruction if `VICTORY_DLSS_RR_DLL` names its model:
/// NGX starts once a process, with the folders of the models it is given
/// then, so every test asks for both.
fn with_rr(mut setup: Setup) -> Setup {
    let model = std::env::var_os("VICTORY_DLSS_RR_DLL").map(PathBuf::from);
    let preset = std::env::var("VICTORY_DLSS_RR_PRESET").ok();
    setup.rr = check_rr(
        Some("1"),
        model.as_deref(),
        preset.as_deref(),
        ngx::file_version,
    )
    .inspect_err(|why| eprintln!("no ray reconstruction: {why}"))
    .ok()
    .flatten();
    setup
}

/// The colour of every rendered pixel.
const COLOUR: [f32; 4] = [0.5, 0.25, 0.125, 1.0];

fn texture(
    device: &ID3D12Device,
    (w, h): (u32, u32),
    format: DXGI_FORMAT,
    flags: D3D12_RESOURCE_FLAGS,
    state: D3D12_RESOURCE_STATES,
) -> ID3D12Resource {
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(w),
        Height: h,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Flags: flags,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation into our out value.
    unsafe {
        device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made)
    }
    .unwrap();
    made.unwrap()
}

/// Half floats to floats (normal numbers and zero: what DLSS writes here).
fn half(bits: u16) -> f32 {
    let (sign, exp, man) = (
        (bits >> 15) as u32,
        ((bits >> 10) & 0x1f) as u32,
        (bits & 0x3ff) as u32,
    );
    if exp == 0 {
        let sign = if sign == 1 { -1.0 } else { 1.0 };
        return sign * man as f32 * 2f32.powi(-24);
    }
    f32::from_bits(sign << 31 | (exp + 112) << 23 | man << 13)
}

#[test]
#[ignore = "needs an NVIDIA RTX card, NGX from its driver and VICTORY_DLSS_DLL"]
fn dlss_upscales_synthetic_frames_on_the_card() {
    let model = std::env::var_os("VICTORY_DLSS_DLL").map(PathBuf::from);
    let preset = std::env::var("VICTORY_DLSS_PRESET").ok();
    let setup = match check(
        Some("1"),
        Some("quality"),
        preset.as_deref(),
        model.as_deref(),
        ngx::file_version,
        ngx::core_path,
    ) {
        Readiness::Ready(setup) => with_rr(setup),
        other => {
            eprintln!("DLSS device test skipped: {other:?}");
            return;
        }
    };
    eprintln!(
        "DLSS model {} version {:?}, preset {}",
        setup.model.display(),
        setup.version,
        setup.preset.name()
    );
    let host = crate::host::host().expect("a host GPU");
    let ngx = ngx_with(&setup).expect("NGX starts on the host device and runs DLSS");
    let (display, mode) = ((1920, 1080), Mode::Quality);
    let render = render_size(display, mode.scale());
    let flags = Flags {
        hdr: true,
        depth_inverted: true,
        auto_exposure: true,
        ..Flags::default()
    };
    let feature = Feature::made(
        ngx,
        Create {
            render,
            display,
            flags,
            mode,
        },
    )
    .expect("the DLSS feature is made");
    eprintln!(
        "DLSS feature made: {render:?} to {display:?}, DLSS's own render size {:?}",
        feature.optimal
    );
    assert!(
        feature
            .optimal
            .is_some_and(|(w, h)| w > 0 && h > 0 && w <= display.0 && h <= display.1)
    );
    // Our scales give DLSS's own render sizes at the user's 2560x1440.
    for mode in [
        Mode::Quality,
        Mode::Balanced,
        Mode::Performance,
        Mode::UltraPerformance,
        Mode::Dlaa,
    ] {
        let ours = render_size((2560, 1440), mode.scale());
        let dlss = optimal_size(ngx, Kind::SuperResolution, (2560, 1440), mode)
            .expect("DLSS's optimal settings");
        eprintln!("{}: ours {ours:?}, DLSS's {dlss:?}", mode.name());
        assert_eq!(ours, dlss, "{}", mode.name());
    }

    let d = &host.device;
    let target = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
    let rt = D3D12_RESOURCE_STATE_RENDER_TARGET;
    let colour = texture(d, render, DXGI_FORMAT_R16G16B16A16_FLOAT, target, rt);
    let depth = texture(d, render, DXGI_FORMAT_R32_FLOAT, target, rt);
    let motion = texture(d, render, DXGI_FORMAT_R16G16_FLOAT, target, rt);
    let output = texture(
        d,
        display,
        DXGI_FORMAT_R16G16B16A16_FLOAT,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
    );
    // SAFETY: a plain heap of three render target views.
    let heap: ID3D12DescriptorHeap = unsafe {
        d.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
            NumDescriptors: 3,
            ..Default::default()
        })
    }
    .unwrap();
    // SAFETY: plain queries.
    let (start, step) = unsafe {
        (
            heap.GetCPUDescriptorHandleForHeapStart(),
            d.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV),
        )
    };
    let views: Vec<_> = [(&colour, COLOUR), (&depth, [0.5; 4]), (&motion, [0.0; 4])]
        .into_iter()
        .enumerate()
        .map(|(i, (t, clear))| {
            let at = D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: start.ptr + i * step as usize,
            };
            // SAFETY: a live texture and a slot of our heap.
            unsafe { d.CreateRenderTargetView(t, None, at) };
            (t, at, clear)
        })
        .collect();
    let read =
        D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
    let mut readback = None;
    for frame in 0..8 {
        let list = host.new_list().unwrap();
        let l: &ID3D12GraphicsCommandList = &list.list;
        // SAFETY: an open list, our live textures and views.
        unsafe {
            for (_, at, clear) in &views {
                l.ClearRenderTargetView(*at, clear, None);
            }
            let to_read: Vec<_> = views
                .iter()
                .map(|(t, ..)| crate::host::transition(t, rt, read))
                .collect();
            l.ResourceBarrier(&to_read);
        }
        let (x, y) = jitter_offset(frame, jitter_phase_count(render.0, display.0));
        let frame_values = Frame {
            jitter: [x, y],
            motion_scale: [1.0, 1.0],
            render,
            reset: frame == 0,
            pre_exposure: 1.0,
            frame_ms: 16.7,
            camera: None,
        };
        let textures = Textures {
            color: &colour,
            depth: &depth,
            motion: &motion,
            exposure: None,
            reactive: None,
            output: &output,
            guides: None,
        };
        feature
            .record(l, &textures, &frame_values)
            .expect("DLSS evaluates");
        // SAFETY: as above.
        unsafe {
            let back: Vec<_> = views
                .iter()
                .map(|(t, ..)| crate::host::transition(t, read, rt))
                .collect();
            l.ResourceBarrier(&back);
            if frame == 7 {
                l.ResourceBarrier(&[crate::host::transition(
                    &output,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                readback = Some(copy_back(d, l, &output));
            }
        }
        list.close();
        host.execute(&[&list]);
    }
    // SAFETY: plain query.
    unsafe { d.GetDeviceRemovedReason() }.expect("the device is still there");
    let (buffer, footprint) = readback.unwrap();
    let mut mapped = std::ptr::null_mut();
    // SAFETY: a read-back buffer the card has finished writing.
    unsafe { buffer.Map(0, None, Some(&mut mapped)) }.unwrap();
    let pitch = footprint.Footprint.RowPitch as usize;
    let pixel = |x: usize, y: usize| {
        // SAFETY: inside the mapped footprint (8 bytes a texel).
        let p = unsafe {
            mapped
                .cast::<u8>()
                .add(footprint.Offset as usize + y * pitch + x * 8)
                .cast::<[u16; 4]>()
                .read_unaligned()
        };
        p.map(half)
    };
    let samples = [pixel(960, 540), pixel(10, 10), pixel(1900, 1070)];
    // SAFETY: mapped above.
    unsafe { buffer.Unmap(0, None) };
    eprintln!("DLSS output pixels: {samples:?}");
    for got in samples {
        for (c, (g, want)) in got.iter().zip(COLOUR).enumerate().take(3) {
            assert!(
                (g - want).abs() < 0.05,
                "channel {c}: {g} for {want} ({samples:?})"
            );
        }
    }
}

/// A title texture (our console object), as the title makes one.
fn title_texture(
    (w, h): (u32, u32),
    format: DXGI_FORMAT,
    flags: D3D12_RESOURCE_FLAGS,
    state: D3D12_RESOURCE_STATES,
) -> *const c_void {
    use crate::object::{S_OK, guid};
    use windows::core::Interface;
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(w),
        Height: h,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Flags: flags,
        ..Default::default()
    };
    let id = ID3D12Resource::IID;
    let iid = guid(id.data1, id.data2, id.data3, id.data4);
    let null = std::ptr::null();
    let mut texture = null;
    // The title's descriptions use the PC layout.
    let made = crate::resource::create_committed(
        null,
        (&raw const heap).cast(),
        0,
        (&raw const desc).cast(),
        state.0 as u32,
        null.cast(),
        &iid,
        &mut texture,
    );
    assert_eq!(made, S_OK);
    texture.cast()
}

/// The path a title dispatch takes, on title textures: their host copies
/// brought to DLSS's states on a host list ([`evaluate_in`]), then run.
#[test]
#[ignore = "needs an NVIDIA RTX card, NGX from its driver and VICTORY_DLSS_DLL"]
fn dlss_evaluates_title_textures_on_a_host_list() {
    let model = std::env::var_os("VICTORY_DLSS_DLL").map(PathBuf::from);
    let preset = std::env::var("VICTORY_DLSS_PRESET").ok();
    let setup = match check(
        Some("1"),
        Some("quality"),
        preset.as_deref(),
        model.as_deref(),
        ngx::file_version,
        ngx::core_path,
    ) {
        Readiness::Ready(setup) => with_rr(setup),
        other => {
            eprintln!("DLSS device test skipped: {other:?}");
            return;
        }
    };
    let host = crate::host::host().expect("a host GPU");
    let ngx = ngx_with(&setup).expect("NGX starts on the host device and runs DLSS");
    let (display, render) = ((2560, 1440), (1707, 960));
    let flags = Flags {
        hdr: true,
        depth_inverted: true,
        auto_exposure: true,
        ..Flags::default()
    };
    let feature = Feature::made(
        ngx,
        Create {
            render,
            display,
            flags,
            mode: Mode::Quality,
        },
    )
    .expect("the DLSS feature is made");
    let target = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
    let rt = D3D12_RESOURCE_STATE_RENDER_TARGET;
    let inputs = Inputs {
        color: title_texture(render, DXGI_FORMAT_R16G16B16A16_FLOAT, target, rt),
        depth: title_texture(render, DXGI_FORMAT_R32_FLOAT, target, rt),
        motion: title_texture(render, DXGI_FORMAT_R16G16_FLOAT, target, rt),
        exposure: std::ptr::null(),
        reactive: std::ptr::null(),
        output: title_texture(
            display,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        ),
    };
    assert!(crate::external::host_texture(inputs.output).is_some_and(|t| t.unordered));
    for frame in 0..3 {
        let list = host.new_list().unwrap();
        let mut pass = crate::external::Pass::new(&list);
        let values = Frame {
            jitter: [0.25, -0.25],
            motion_scale: [1.0, 1.0],
            render,
            reset: frame == 0,
            pre_exposure: 1.0,
            frame_ms: 16.7,
            camera: None,
        };
        evaluate_in(&feature, &mut pass, &inputs, &values)
            .expect("DLSS evaluates on the title's textures");
        list.close();
        host.execute(&[&list]);
    }
    // SAFETY: plain query.
    unsafe { host.device.GetDeviceRemovedReason() }.expect("the device is still there");
    // A null texture is said, not sent to NGX.
    let list = host.new_list().unwrap();
    let mut pass = crate::external::Pass::new(&list);
    let values = Frame {
        jitter: [0.0; 2],
        motion_scale: [1.0; 2],
        render,
        reset: false,
        pre_exposure: 1.0,
        frame_ms: 16.7,
        camera: None,
    };
    let why = evaluate_in(
        &feature,
        &mut pass,
        &Inputs {
            depth: std::ptr::null(),
            ..inputs
        },
        &values,
    )
    .unwrap_err();
    assert!(why.contains("depth"), "{why}");
    list.close();
}

/// The preset hint reaches the model: what each feature adds to DLSS's
/// memory on the card is the model's (the programming guide's table at
/// 2560x1440 on RTX 40 and 50 cards: 144 MB for K, 201 MB for L, 204 MB for
/// M), and the DLL's default at Quality is K. Alone in its process, so that
/// no feature released before it is cached and reused:
///
/// ```text
/// VICTORY_DLSS_DLL=<...> cargo test -p victory-gpu --lib -- --ignored --exact dlss::device_tests::the_preset_hint_picks_the_model
/// ```
#[test]
#[ignore = "needs an NVIDIA RTX card, NGX from its driver and VICTORY_DLSS_DLL"]
fn the_preset_hint_picks_the_model() {
    let model = std::env::var_os("VICTORY_DLSS_DLL").map(PathBuf::from);
    let setup = match check(
        Some("1"),
        Some("quality"),
        None,
        model.as_deref(),
        ngx::file_version,
        ngx::core_path,
    ) {
        Readiness::Ready(setup) => with_rr(setup),
        other => {
            eprintln!("DLSS device test skipped: {other:?}");
            return;
        }
    };
    let ngx = ngx_with(&setup).expect("NGX starts on the host device and runs DLSS");
    let create = Create {
        render: (1707, 960),
        display: (2560, 1440),
        flags: Flags {
            hdr: true,
            depth_inverted: true,
            auto_exposure: true,
            ..Flags::default()
        },
        mode: Mode::Quality,
    };
    // All kept alive: each adds its own.
    let mut made = Vec::new();
    for preset in [Preset::K, Preset::M, Preset::Default, Preset::L, Preset::J] {
        let feature = Feature::made_with(ngx, create, preset).expect("the DLSS feature is made");
        let mib = feature.vram.expect("DLSS's stats") as f64 / 1048576.0;
        eprintln!("preset {}: {mib:.1} MiB", preset.name());
        made.push((preset, mib, feature));
    }
    let of = |p: Preset| made.iter().find(|(q, ..)| *q == p).unwrap().1;
    let near = |a: f64, b: f64| (a - b).abs() <= 0.05 * b;
    assert!(of(Preset::M) > 1.2 * of(Preset::K), "M is the larger model");
    assert!(of(Preset::L) > 1.2 * of(Preset::K), "L is the larger model");
    assert!(near(of(Preset::J), of(Preset::K)), "J is K's size");
    assert!(
        near(of(Preset::Default), of(Preset::K)),
        "the default at Quality is K"
    );
}

/// Records a copy of `texture` into a new read-back buffer.
///
/// # Safety
/// An open list; `texture` in the copy-source state.
unsafe fn copy_back(
    d: &ID3D12Device,
    l: &ID3D12GraphicsCommandList,
    texture: &ID3D12Resource,
) -> (ID3D12Resource, D3D12_PLACED_SUBRESOURCE_FOOTPRINT) {
    let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    let mut total = 0;
    // SAFETY: the caller's; plain creation and queries.
    unsafe {
        d.GetCopyableFootprints(
            &texture.GetDesc(),
            0,
            1,
            0,
            Some(&mut footprint),
            None,
            None,
            Some(&mut total),
        );
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_READBACK,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: total,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        d.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &desc,
            D3D12_RESOURCE_STATE_COPY_DEST,
            None,
            &mut buffer,
        )
        .unwrap();
        let buffer = buffer.unwrap();
        let to = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&buffer),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: footprint,
            },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(texture),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: 0,
            },
        };
        l.CopyTextureRegion(&to, 0, 0, 0, &from, None);
        (buffer, footprint)
    }
}

#[test]
fn halves_convert() {
    assert_eq!(half(0x3c00), 1.0);
    assert_eq!(half(0x3800), 0.5);
    assert_eq!(half(0x3400), 0.25);
    assert_eq!(half(0x0000), 0.0);
}

/// DLSS's setup with ray reconstruction, or why the test is skipped.
fn rr_setup() -> Option<Setup> {
    let model = std::env::var_os("VICTORY_DLSS_DLL").map(PathBuf::from);
    let setup = match check(
        Some("1"),
        Some("dlaa"),
        None,
        model.as_deref(),
        ngx::file_version,
        ngx::core_path,
    ) {
        Readiness::Ready(setup) => with_rr(setup),
        other => {
            eprintln!("ray reconstruction device test skipped: {other:?}");
            return None;
        }
    };
    if setup.rr.is_none() {
        eprintln!(
            "ray reconstruction device test skipped: VICTORY_DLSS_RR_DLL names no nvngx_dlssd.dll"
        );
        return None;
    }
    Some(setup)
}

/// Ray reconstruction on frames of ours: NGX runs it, its feature is made
/// at the user's size, and a flat colour with flat guides comes out as it
/// went in.
#[test]
#[ignore = "needs an NVIDIA RTX card, NGX from its driver, VICTORY_DLSS_DLL and VICTORY_DLSS_RR_DLL"]
fn ray_reconstruction_denoises_synthetic_frames_on_the_card() {
    let Some(setup) = rr_setup() else { return };
    let rr = setup.rr.clone().unwrap();
    eprintln!(
        "ray reconstruction model {} version {:?}",
        rr.model.display(),
        rr.version
    );
    let host = crate::host::host().expect("a host GPU");
    let ngx = ngx_with(&setup).expect("NGX starts on the host device");
    let preset = ngx.rr.clone().expect("NGX runs ray reconstruction here");
    let (display, mode) = ((1920, 1080), Mode::Quality);
    let render = render_size(display, mode.scale());
    let flags = Flags {
        hdr: true,
        depth_inverted: true,
        auto_exposure: true,
        ..Flags::default()
    };
    let create = Create {
        render,
        display,
        flags,
        mode,
    };
    let feature = Feature::made_as(ngx, create, Kind::RayReconstruction(preset), ngx.preset)
        .expect("the ray reconstruction feature is made");
    eprintln!(
        "ray reconstruction feature: {render:?} to {display:?}, its own render size {:?}, {:?} MiB",
        feature.optimal,
        feature.vram.map(|b| b / 1048576)
    );
    // At the user's 2560x1440 too, DLAA (the play set's mode).
    let dlaa = Feature::made_as(
        ngx,
        Create {
            render: (2560, 1440),
            display: (2560, 1440),
            flags,
            mode: Mode::Dlaa,
        },
        Kind::RayReconstruction(preset),
        ngx.preset,
    )
    .expect("the ray reconstruction feature is made at 2560x1440");
    eprintln!(
        "at 2560x1440 DLAA: {:?} MiB",
        dlaa.vram.map(|b| b / 1048576)
    );
    drop(dlaa);

    let d = &host.device;
    let target = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
    let rt = D3D12_RESOURCE_STATE_RENDER_TARGET;
    let colour = texture(d, render, DXGI_FORMAT_R16G16B16A16_FLOAT, target, rt);
    let depth = texture(d, render, DXGI_FORMAT_R32_FLOAT, target, rt);
    let motion = texture(d, render, DXGI_FORMAT_R16G16_FLOAT, target, rt);
    let diffuse = texture(d, render, DXGI_FORMAT_R8G8B8A8_UNORM, target, rt);
    let specular = texture(d, render, DXGI_FORMAT_R8G8B8A8_UNORM, target, rt);
    let normals = texture(d, render, DXGI_FORMAT_R16G16B16A16_FLOAT, target, rt);
    let output = texture(
        d,
        display,
        DXGI_FORMAT_R16G16B16A16_FLOAT,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
    );
    let inputs = [
        (&colour, COLOUR),
        (&depth, [0.5; 4]),
        (&motion, [0.0; 4]),
        (&diffuse, [0.5, 0.5, 0.5, 1.0]),
        (&specular, [0.04, 0.04, 0.04, 1.0]),
        (&normals, [0.0, 0.0, -1.0, 0.5]),
    ];
    // SAFETY: a plain heap of render target views.
    let heap: ID3D12DescriptorHeap = unsafe {
        d.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
            NumDescriptors: inputs.len() as u32,
            ..Default::default()
        })
    }
    .unwrap();
    // SAFETY: plain queries.
    let (start, step) = unsafe {
        (
            heap.GetCPUDescriptorHandleForHeapStart(),
            d.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV),
        )
    };
    let views: Vec<_> = inputs
        .into_iter()
        .enumerate()
        .map(|(i, (t, clear))| {
            let at = D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: start.ptr + i * step as usize,
            };
            // SAFETY: a live texture and a slot of our heap.
            unsafe { d.CreateRenderTargetView(t, None, at) };
            (t, at, clear)
        })
        .collect();
    let read =
        D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
    let mut readback = None;
    for frame in 0..8 {
        let list = host.new_list().unwrap();
        let l: &ID3D12GraphicsCommandList = &list.list;
        // SAFETY: an open list, our live textures and views.
        unsafe {
            for (_, at, clear) in &views {
                l.ClearRenderTargetView(*at, clear, None);
            }
            let to_read: Vec<_> = views
                .iter()
                .map(|(t, ..)| crate::host::transition(t, rt, read))
                .collect();
            l.ResourceBarrier(&to_read);
        }
        let (x, y) = jitter_offset(frame, jitter_phase_count(render.0, display.0));
        let values = Frame {
            jitter: [x, y],
            motion_scale: [1.0, 1.0],
            render,
            reset: frame == 0,
            pre_exposure: 1.0,
            frame_ms: 16.7,
            camera: None,
        };
        let aspect = render.0 as f32 / render.1 as f32;
        let textures = Textures {
            color: &colour,
            depth: &depth,
            motion: &motion,
            exposure: None,
            reactive: None,
            output: &output,
            guides: Some(Guides {
                diffuse: &diffuse,
                specular: &specular,
                normals: &normals,
                hit_distance: None,
                world_to_view: rr::IDENTITY,
                view_to_clip: rr::view_to_clip(aspect),
            }),
        };
        feature
            .record(l, &textures, &values)
            .expect("ray reconstruction evaluates");
        // Without guides it is refused before NGX.
        let bare = Textures {
            guides: None,
            ..textures
        };
        assert!(feature.record(l, &bare, &values).is_err());
        // SAFETY: as above.
        unsafe {
            let back: Vec<_> = views
                .iter()
                .map(|(t, ..)| crate::host::transition(t, read, rt))
                .collect();
            l.ResourceBarrier(&back);
            if frame == 7 {
                l.ResourceBarrier(&[crate::host::transition(
                    &output,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                readback = Some(copy_back(d, l, &output));
            }
        }
        list.close();
        host.execute(&[&list]);
    }
    // SAFETY: plain query.
    unsafe { d.GetDeviceRemovedReason() }.expect("the device is still there");
    let (buffer, footprint) = readback.unwrap();
    let mut mapped = std::ptr::null_mut();
    // SAFETY: a read-back buffer the card has finished writing.
    unsafe { buffer.Map(0, None, Some(&mut mapped)) }.unwrap();
    let pitch = footprint.Footprint.RowPitch as usize;
    let pixel = |x: usize, y: usize| {
        // SAFETY: inside the mapped footprint (8 bytes a texel).
        let p = unsafe {
            mapped
                .cast::<u8>()
                .add(footprint.Offset as usize + y * pitch + x * 8)
                .cast::<[u16; 4]>()
                .read_unaligned()
        };
        p.map(half)
    };
    let samples = [pixel(960, 540), pixel(10, 10), pixel(1900, 1070)];
    // SAFETY: mapped above.
    unsafe { buffer.Unmap(0, None) };
    eprintln!("ray reconstruction output pixels: {samples:?}");
    for got in samples {
        for (c, (g, want)) in got.iter().zip(COLOUR).enumerate().take(3) {
            assert!(
                (g - want).abs() < 0.08,
                "channel {c}: {g} for {want} ({samples:?})"
            );
        }
    }
}

/// The path a title dispatch takes with ray reconstruction: the guides made
/// by our pass from the title's depth, then NGX's evaluation, on a host
/// list, with a guide shown over the output last; the card is still there.
#[test]
#[ignore = "needs an NVIDIA RTX card, NGX from its driver, VICTORY_DLSS_DLL and VICTORY_DLSS_RR_DLL"]
fn ray_reconstruction_evaluates_title_textures_on_a_host_list() {
    let Some(setup) = rr_setup() else { return };
    let host = crate::host::host().expect("a host GPU");
    let ngx = ngx_with(&setup).expect("NGX starts on the host device");
    let preset = ngx.rr.clone().expect("NGX runs ray reconstruction here");
    let (display, render) = ((2560, 1440), (2560, 1440));
    let flags = Flags {
        hdr: true,
        depth_inverted: true,
        auto_exposure: true,
        ..Flags::default()
    };
    let feature = Feature::made_as(
        ngx,
        Create {
            render,
            display,
            flags,
            mode: Mode::Dlaa,
        },
        Kind::RayReconstruction(preset),
        ngx.preset,
    )
    .expect("the ray reconstruction feature is made");
    let target = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
    let rt = D3D12_RESOURCE_STATE_RENDER_TARGET;
    let inputs = Inputs {
        color: title_texture(render, DXGI_FORMAT_R16G16B16A16_FLOAT, target, rt),
        depth: title_texture(render, DXGI_FORMAT_R32_FLOAT, target, rt),
        motion: title_texture(render, DXGI_FORMAT_R16G16_FLOAT, target, rt),
        exposure: std::ptr::null(),
        reactive: std::ptr::null(),
        output: title_texture(
            display,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        ),
    };
    for show in [0, 0, 0, 2] {
        rr::show_for_test(show);
        let list = host.new_list().unwrap();
        let mut pass = crate::external::Pass::new(&list);
        let values = Frame {
            jitter: [0.25, -0.25],
            motion_scale: [1.0, 1.0],
            render,
            reset: false,
            pre_exposure: 1.0,
            frame_ms: 16.7,
            camera: None,
        };
        rr::evaluate_in(&feature, &mut pass, &inputs, &values)
            .expect("ray reconstruction evaluates on the title's textures");
        list.close();
        host.execute_sync_internal(&list);
    }
    rr::show_for_test(0);
    // SAFETY: plain query.
    unsafe { host.device.GetDeviceRemovedReason() }.expect("the device is still there");
}
