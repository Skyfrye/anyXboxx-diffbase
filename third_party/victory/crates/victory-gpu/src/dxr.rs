//! Host hardware ray tracing (DXR Tier 1.1) via `ID3D12Device5` and
//! `ID3D12GraphicsCommandList4`.
//!
//! Provides clean BLAS/TLAS construction and `RaytracingAccelerationStructure`
//! SRV creation on NVIDIA/AMD/Intel GPUs supporting DXR Tier 1.1 (`RayQuery` /
//! `TraceRayInline`).

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

/// A host GPU acceleration structure buffer (BLAS or TLAS) and its GPU VA.
pub struct AccelerationStructure {
    pub buffer: ID3D12Resource,
    pub gpu_va: u64,
    pub size: u64,
}

/// Triangle geometry input for [`DxrContext::build_blas`].
#[derive(Clone, Copy, Debug)]
pub struct TriangleGeometry {
    pub vertex_gpu_va: u64,
    pub vertex_count: u32,
    pub vertex_stride: u64,
    pub vertex_format: DXGI_FORMAT,
    pub index_gpu_va: u64,
    pub index_count: u32,
    pub index_format: DXGI_FORMAT,
    pub transform_gpu_va: u64,
    pub flags: D3D12_RAYTRACING_GEOMETRY_FLAGS,
}

/// Instance input for [`DxrContext::build_tlas`].
#[derive(Clone, Copy, Debug)]
pub struct Instance {
    /// 3x4 row-major object-to-world transform.
    pub transform: [[f32; 4]; 3],
    /// 24-bit user instance ID (`CommittedInstanceID`).
    pub instance_id: u32,
    /// 8-bit instance inclusion mask (`TraceRayInline` mask).
    pub instance_mask: u8,
    /// 24-bit hit group offset (0 for inline `RayQuery`).
    pub hit_group_offset: u32,
    /// 8-bit `D3D12_RAYTRACING_INSTANCE_FLAGS`.
    pub flags: u8,
    /// GPU virtual address of the host BLAS.
    pub blas_gpu_va: u64,
}

/// D3D12 `D3D12_RAYTRACING_INSTANCE_DESC` (64 bytes, 16-byte aligned).
#[repr(C)]
#[derive(Clone, Copy)]
struct RawInstanceDesc {
    transform: [[f32; 4]; 3],
    id_and_mask: u32,
    offset_and_flags: u32,
    acceleration_structure: u64,
}

const _: () = assert!(size_of::<RawInstanceDesc>() == 64);

/// Host DXR Tier 1.1 context wrapping `ID3D12Device5`.
pub struct DxrContext {
    pub device5: ID3D12Device5,
    pub tier: D3D12_RAYTRACING_TIER,
}

impl DxrContext {
    /// Queries `ID3D12Device5` and checks for DXR Tier 1.1 (`RayQuery`) support.
    pub fn new(device: &ID3D12Device) -> Option<Self> {
        let device5: ID3D12Device5 = device.cast().ok()?;
        let mut opts = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
        // SAFETY: valid struct pointer and size for CheckFeatureSupport.
        let ok = unsafe {
            device5
                .CheckFeatureSupport(
                    D3D12_FEATURE_D3D12_OPTIONS5,
                    (&raw mut opts).cast(),
                    size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS5>() as u32,
                )
                .is_ok()
        };
        if !ok || opts.RaytracingTier.0 < D3D12_RAYTRACING_TIER_1_1.0 {
            return None;
        }
        Some(Self { device5, tier: opts.RaytracingTier })
    }

    /// Allocates a default-heap UAV buffer in `initial_state` (256-byte aligned).
    pub fn create_as_buffer(
        &self,
        size: u64,
        initial_state: D3D12_RESOURCE_STATES,
    ) -> windows::core::Result<ID3D12Resource> {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Alignment: 0,
            Width: size.max(256).next_multiple_of(256),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        };
        let mut res: Option<ID3D12Resource> = None;
        // SAFETY: valid device and resource descriptor.
        unsafe {
            self.device5.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, initial_state, None, &mut res)?;
        }
        Ok(res.expect("CreateCommittedResource returned S_OK with null resource"))
    }

    /// Allocates an upload-heap buffer and copies `bytes` into it.
    /// A persistently mapped upload buffer of `size` bytes: (buffer, CPU address, GPU address).
    fn mapped_upload(&self, size: u64) -> windows::core::Result<(ID3D12Resource, *mut u8, u64)> {
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Alignment: 0,
            Width: size,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_NONE,
        };
        let mut res: Option<ID3D12Resource> = None;
        // SAFETY: valid device and upload buffer descriptor; upload heaps may
        // stay mapped for the buffer's life.
        unsafe {
            self.device5.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_GENERIC_READ, None, &mut res)?;
            let buf = res.expect("CreateCommittedResource returned S_OK with null resource");
            let mut ptr = std::ptr::null_mut();
            buf.Map(0, None, Some(&mut ptr))?;
            let gpu = buf.GetGPUVirtualAddress();
            Ok((buf, ptr.cast::<u8>(), gpu))
        }
    }

    pub fn create_upload_buffer(&self, bytes: &[u8]) -> windows::core::Result<ID3D12Resource> {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_UPLOAD,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Alignment: 0,
            Width: (bytes.len() as u64).max(256).next_multiple_of(256),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_NONE,
        };
        let mut res: Option<ID3D12Resource> = None;
        // SAFETY: valid device and upload buffer descriptor.
        unsafe {
            self.device5.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_GENERIC_READ,
                None,
                &mut res,
            )?;
            let buf = res.expect("CreateCommittedResource returned S_OK with null resource");
            if !bytes.is_empty() {
                let mut ptr = std::ptr::null_mut();
                buf.Map(0, None, Some(&mut ptr))?;
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), bytes.len());
                buf.Unmap(0, None);
            }
            Ok(buf)
        }
    }

    /// Records a hardware BLAS build onto `list` and appends a UAV barrier.
    /// Caller must keep the returned scratch buffer alive until `list` finishes on the GPU.
    pub fn build_blas(
        &self,
        list: &ID3D12GraphicsCommandList,
        geometries: &[TriangleGeometry],
        flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS,
    ) -> windows::core::Result<(AccelerationStructure, ID3D12Resource)> {
        let list4: ID3D12GraphicsCommandList4 = list.cast()?;
        let descs: Vec<D3D12_RAYTRACING_GEOMETRY_DESC> = geometries
            .iter()
            .map(|g| D3D12_RAYTRACING_GEOMETRY_DESC {
                Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
                Flags: g.flags,
                Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                    Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                        Transform3x4: g.transform_gpu_va,
                        IndexFormat: g.index_format,
                        VertexFormat: g.vertex_format,
                        IndexCount: g.index_count,
                        VertexCount: g.vertex_count,
                        IndexBuffer: g.index_gpu_va,
                        VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                            StartAddress: g.vertex_gpu_va,
                            StrideInBytes: g.vertex_stride,
                        },
                    },
                },
            })
            .collect();

        let inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
            Flags: flags,
            NumDescs: descs.len() as u32,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                pGeometryDescs: descs.as_ptr(),
            },
        };

        let mut prebuild = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        // SAFETY: `descs` lives through GetRaytracingAccelerationStructurePrebuildInfo and Build.
        unsafe {
            self.device5.GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut prebuild);
        }

        let dest = self.create_as_buffer(
            prebuild.ResultDataMaxSizeInBytes,
            D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
        )?;
        let scratch = self.create_as_buffer(
            prebuild.ScratchDataSizeInBytes,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )?;

        // SAFETY: valid buffers and open command list.
        let (dest_va, scratch_va) = unsafe { (dest.GetGPUVirtualAddress(), scratch.GetGPUVirtualAddress()) };
        let build = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            DestAccelerationStructureData: dest_va,
            Inputs: inputs,
            SourceAccelerationStructureData: 0,
            ScratchAccelerationStructureData: scratch_va,
        };
        let barrier = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                    pResource: unsafe { std::mem::transmute_copy(&dest) },
                }),
            },
        };
        // SAFETY: valid build desc and UAV barrier on open command list.
        unsafe {
            list4.BuildRaytracingAccelerationStructure(&build, None);
            list4.ResourceBarrier(&[barrier]);
        }

        Ok((
            AccelerationStructure {
                buffer: dest,
                gpu_va: dest_va,
                size: prebuild.ResultDataMaxSizeInBytes,
            },
            scratch,
        ))
    }

    /// Records a hardware TLAS build onto `list` and appends a UAV barrier.
    /// Caller must keep the returned scratch and instance upload buffers alive
    /// until `list` finishes on the GPU.
    pub fn build_tlas(
        &self,
        list: &ID3D12GraphicsCommandList,
        instances: &[Instance],
        flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS,
    ) -> windows::core::Result<(AccelerationStructure, ID3D12Resource, ID3D12Resource)> {
        let list4: ID3D12GraphicsCommandList4 = list.cast()?;
        let raw: Vec<RawInstanceDesc> = instances
            .iter()
            .map(|inst| RawInstanceDesc {
                transform: inst.transform,
                id_and_mask: (inst.instance_id & 0x00ff_ffff) | (u32::from(inst.instance_mask) << 24),
                offset_and_flags: (inst.hit_group_offset & 0x00ff_ffff) | (u32::from(inst.flags) << 24),
                acceleration_structure: inst.blas_gpu_va,
            })
            .collect();
        // SAFETY: `RawInstanceDesc` is `#[repr(C)]` plain data.
        let bytes = unsafe {
            std::slice::from_raw_parts(raw.as_ptr().cast::<u8>(), raw.len() * size_of::<RawInstanceDesc>())
        };
        let inst_buf = self.create_upload_buffer(bytes)?;
        // SAFETY: valid upload buffer.
        let inst_va = if raw.is_empty() { 0 } else { unsafe { inst_buf.GetGPUVirtualAddress() } };

        let inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL,
            Flags: flags,
            NumDescs: raw.len() as u32,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                InstanceDescs: inst_va,
            },
        };

        let mut prebuild = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        // SAFETY: valid inputs.
        unsafe {
            self.device5.GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut prebuild);
        }

        let dest = self.create_as_buffer(
            prebuild.ResultDataMaxSizeInBytes,
            D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
        )?;
        let scratch = self.create_as_buffer(
            prebuild.ScratchDataSizeInBytes,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )?;
        // SAFETY: valid buffers.
        let (dest_va, scratch_va) = unsafe { (dest.GetGPUVirtualAddress(), scratch.GetGPUVirtualAddress()) };

        let build = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            DestAccelerationStructureData: dest_va,
            Inputs: inputs,
            SourceAccelerationStructureData: 0,
            ScratchAccelerationStructureData: scratch_va,
        };
        let barrier = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                    pResource: unsafe { std::mem::transmute_copy(&dest) },
                }),
            },
        };
        // SAFETY: valid build desc and UAV barrier on open command list.
        unsafe {
            list4.BuildRaytracingAccelerationStructure(&build, None);
            list4.ResourceBarrier(&[barrier]);
        }

        Ok((
            AccelerationStructure {
                buffer: dest,
                gpu_va: dest_va,
                size: prebuild.ResultDataMaxSizeInBytes,
            },
            scratch,
            inst_buf,
        ))
    }

    /// Writes a `D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE` SRV at `dest`.
    pub fn write_tlas_srv(&self, tlas_gpu_va: u64, dest: D3D12_CPU_DESCRIPTOR_HANDLE) {
        let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_UNKNOWN,
            ViewDimension: D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                RaytracingAccelerationStructure: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_SRV {
                    Location: tlas_gpu_va,
                },
            },
        };
        // SAFETY: `pResource` must be null for RTAS SRVs per D3D12 spec.
        unsafe {
            self.device5.CreateShaderResourceView(None, Some(&desc), dest);
        }
    }
}

/// Geometry uploads for BLAS builds, sub-allocated from large mapped chunks
/// instead of two `CreateCommittedResource` calls per geometry (about 390
/// geometries a frame in the open world). The chunks a list reads go with
/// that list ([`UploadArena::take`]) and are freed when it has run.
pub struct UploadArena {
    /// The chunk being filled: (buffer, CPU address, GPU address, size, used).
    chunk: Option<(ID3D12Resource, *mut u8, u64, u64, u64)>,
    /// Chunks (and oversized single uploads) the open list reads.
    done: Vec<ID3D12Resource>,
}

// SAFETY: the mapped address is only written under the scene's lock.
unsafe impl Send for UploadArena {}

const ARENA_CHUNK: u64 = 16 << 20;

impl Default for UploadArena {
    fn default() -> Self {
        Self { chunk: None, done: Vec::new() }
    }
}

impl UploadArena {
    /// Copies `bytes` into upload memory the open list may read; its GPU address.
    pub fn put(&mut self, dxr: &DxrContext, bytes: &[u8]) -> windows::core::Result<u64> {
        let need = (bytes.len() as u64).max(1).next_multiple_of(256);
        if need > ARENA_CHUNK / 4 {
            let buf = dxr.create_upload_buffer(bytes)?;
            // SAFETY: a live buffer.
            let va = unsafe { buf.GetGPUVirtualAddress() };
            self.done.push(buf);
            return Ok(va);
        }
        if self.chunk.as_ref().is_none_or(|c| c.4 + need > c.3) {
            if let Some(full) = self.chunk.take() {
                self.done.push(full.0);
            }
            let (buf, cpu, gpu) = dxr.mapped_upload(ARENA_CHUNK)?;
            self.chunk = Some((buf, cpu, gpu, ARENA_CHUNK, 0));
        }
        let c = self.chunk.as_mut().expect("a chunk");
        // SAFETY: `need` bytes from `used` lie inside the mapped chunk.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), c.1.add(c.4 as usize), bytes.len()) };
        let va = c.2 + c.4;
        c.4 += need;
        Ok(va)
    }

    /// Every chunk the open list reads, the one being filled too: they go with
    /// that list; the next list starts a new chunk.
    pub fn take(&mut self) -> Vec<ID3D12Resource> {
        if let Some(c) = self.chunk.take() {
            self.done.push(c.0);
        }
        std::mem::take(&mut self.done)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// End-to-end hardware DXR Tier 1.1 test on the host GPU's RT cores:
    /// builds a BLAS + 2-instance TLAS via `ID3D12Device5`, compiles our
    /// `victory-shader`-emitted SM 6.6 `RayQuery` compute shader, dispatches
    /// 4 rays (2 hits with different transforms/IDs, 1 masked miss, 1 miss),
    /// and verifies exact hit distances, instance IDs, and barycentrics.
    #[test]
    fn hardware_rayquery_traces_blas_and_tlas_on_rt_cores() {
        let Some(host) = crate::host::host() else {
            return;
        };
        let Some(dxr) = DxrContext::new(&host.device) else {
            return; // adapter lacks DXR Tier 1.1
        };

        // Right triangle at z = 5: (0,0,5), (2,0,5), (0,2,5).
        let verts: [[f32; 3]; 3] = [[0.0, 0.0, 5.0], [2.0, 0.0, 5.0], [0.0, 2.0, 5.0]];
        // SAFETY: plain float array.
        let vbytes = unsafe { std::slice::from_raw_parts(verts.as_ptr().cast::<u8>(), size_of_val(&verts)) };
        let vbuf = dxr.create_upload_buffer(vbytes).expect("vertex upload");
        let vva = unsafe { vbuf.GetGPUVirtualAddress() };

        // 4 rays (48 bytes each): [ox, oy, oz, tmin, dx, dy, dz, tmax, flags, mask, 0, 0]
        let ray_rec = |o: [f32; 3], d: [f32; 3], mask: u32| -> [u32; 12] {
            [
                o[0].to_bits(),
                o[1].to_bits(),
                o[2].to_bits(),
                0.001f32.to_bits(),
                d[0].to_bits(),
                d[1].to_bits(),
                d[2].to_bits(),
                100.0f32.to_bits(),
                0,
                mask,
                0,
                0,
            ]
        };
        let mut rays = [[0u32; 12]; 32];
        rays[0] = ray_rec([0.5, 0.5, 0.0], [0.0, 0.0, 1.0], 0xFF); // hits instance 0 at t=5, bary=(0.25, 0.25)
        rays[1] = ray_rec([10.5, 0.5, 0.0], [0.0, 0.0, 1.0], 0xFF); // hits instance 1 at t=7, bary=(0.25, 0.25)
        rays[2] = ray_rec([0.5, 0.5, 0.0], [0.0, 0.0, 1.0], 0x02); // mask 0x02 excludes instance 0 -> miss
        rays[3] = ray_rec([5.0, 5.0, 0.0], [0.0, 0.0, 1.0], 0xFF); // misses both -> miss
        // SAFETY: plain u32 array.
        let rbytes = unsafe { std::slice::from_raw_parts(rays.as_ptr().cast::<u8>(), size_of_val(&rays)) };
        let rbuf = dxr.create_upload_buffer(rbytes).expect("ray upload");

        let hit_bytes = 32 * 32u64;
        let hbuf = dxr.create_as_buffer(hit_bytes, D3D12_RESOURCE_STATE_UNORDERED_ACCESS).expect("hit uav");
        let readback = host.read_back_buffer(hit_bytes).expect("readback");

        // Descriptor heap: slot 0 = TLAS SRV, slot 1 = rays raw SRV, slot 2 = hits raw UAV.
        let heap_desc = D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: 4,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        };
        let heap: ID3D12DescriptorHeap = unsafe { dxr.device5.CreateDescriptorHeap(&heap_desc) }.expect("srv heap");
        let inc = unsafe { dxr.device5.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
        let base_cpu = unsafe { heap.GetCPUDescriptorHandleForHeapStart() };
        let slot = |i: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: base_cpu.ptr + (i * inc) as usize };

        // Root signature: direct heap indexing only (no root params needed).
        let rs_desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
            Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
            Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
                Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                    Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED,
                    ..Default::default()
                },
            },
        };
        let mut blob = None;
        let mut err = None;
        unsafe { D3D12SerializeVersionedRootSignature(&rs_desc, &mut blob, Some(&mut err)) }.expect("serialize rs");
        let blob = blob.expect("rs blob");
        let rs_bytes = unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) };
        let rs: ID3D12RootSignature = unsafe { dxr.device5.CreateRootSignature(0, rs_bytes) }.expect("create rs");

        let cs_bytes = victory_shader::emit::rayquery::probe_trace_cs();
        let pso_desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: unsafe { std::mem::transmute_copy(&rs) },
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: cs_bytes.as_ptr().cast(), BytecodeLength: cs_bytes.len() },
            ..Default::default()
        };
        let pso: ID3D12PipelineState = unsafe { dxr.device5.CreateComputePipelineState(&pso_desc) }.expect("create RayQuery PSO");

        let list = host.new_list().expect("list");
        list.close();
        list.reset();

        // Build BLAS + TLAS on the command list.
        let (blas, _blas_scratch) = dxr
            .build_blas(
                &list.list,
                &[TriangleGeometry {
                    vertex_gpu_va: vva,
                    vertex_count: 3,
                    vertex_stride: 12,
                    vertex_format: DXGI_FORMAT_R32G32B32_FLOAT,
                    index_gpu_va: 0,
                    index_count: 0,
                    index_format: DXGI_FORMAT_UNKNOWN,
                    transform_gpu_va: 0,
                    flags: D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
                }],
                D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
            )
            .expect("build BLAS");

        let (tlas, _tlas_scratch, _inst_buf) = dxr
            .build_tlas(
                &list.list,
                &[
                    Instance {
                        transform: [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]],
                        instance_id: 0x123,
                        instance_mask: 0x01,
                        hit_group_offset: 0,
                        flags: 0,
                        blas_gpu_va: blas.gpu_va,
                    },
                    Instance {
                        transform: [[1.0, 0.0, 0.0, 10.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 2.0]],
                        instance_id: 0x456,
                        instance_mask: 0x02,
                        hit_group_offset: 0,
                        flags: 0,
                        blas_gpu_va: blas.gpu_va,
                    },
                ],
                D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
            )
            .expect("build TLAS");

        // Populate heap slots: 0 = TLAS, 1 = rays SRV, 2 = hits UAV.
        dxr.write_tlas_srv(tlas.gpu_va, slot(0));
        let rays_srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV {
                    FirstElement: 0,
                    NumElements: (size_of_val(&rays) / 4) as u32,
                    StructureByteStride: 0,
                    Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                },
            },
        };
        let hits_uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV {
                    FirstElement: 0,
                    NumElements: (hit_bytes / 4) as u32,
                    StructureByteStride: 0,
                    CounterOffsetInBytes: 0,
                    Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                },
            },
        };
        unsafe {
            dxr.device5.CreateShaderResourceView(&rbuf, Some(&rays_srv), slot(1));
            dxr.device5.CreateUnorderedAccessView(&hbuf, None, Some(&hits_uav), slot(2));
        }

        // Dispatch RayQuery compute shader and copy hits to readback buffer.
        let to_copy = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: unsafe { std::mem::transmute_copy(&hbuf) },
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE,
                }),
            },
        };
        unsafe {
            list.list.SetDescriptorHeaps(&[Some(heap)]);
            list.list.SetComputeRootSignature(&rs);
            list.list.SetPipelineState(&pso);
            list.list.Dispatch(1, 1, 1);
            list.list.ResourceBarrier(&[to_copy]);
            list.list.CopyBufferRegion(&readback, 0, &hbuf, 0, hit_bytes);
        }
        list.close();
        host.execute(&[&list]);

        let mut ptr = std::ptr::null_mut();
        unsafe { readback.Map(0, None, Some(&mut ptr)) }.expect("map readback");
        let out = unsafe { std::slice::from_raw_parts(ptr.cast::<[u32; 8]>(), 4) }.to_vec();
        unsafe { readback.Unmap(0, None) };

        // Ray 0: hit instance 0 at t=5.0, bary=(0.25, 0.25)
        assert_eq!(out[0][0], 1, "ray 0 must hit triangle");
        assert!((f32::from_bits(out[0][1]) - 5.0).abs() < 1e-4, "ray 0 t={}", f32::from_bits(out[0][1]));
        assert_eq!(out[0][2], 0x123, "ray 0 instance_id");
        assert_eq!(out[0][3], 0, "ray 0 prim_idx");
        assert!((f32::from_bits(out[0][4]) - 0.25).abs() < 1e-4, "ray 0 bary u");
        assert!((f32::from_bits(out[0][5]) - 0.25).abs() < 1e-4, "ray 0 bary v");

        // Ray 1: hit instance 1 at t=7.0, bary=(0.25, 0.25)
        assert_eq!(out[1][0], 1, "ray 1 must hit triangle");
        assert!((f32::from_bits(out[1][1]) - 7.0).abs() < 1e-4, "ray 1 t={}", f32::from_bits(out[1][1]));
        assert_eq!(out[1][2], 0x456, "ray 1 instance_id");
        assert_eq!(out[1][3], 0, "ray 1 prim_idx");
        assert!((f32::from_bits(out[1][4]) - 0.25).abs() < 1e-4, "ray 1 bary u");
        assert!((f32::from_bits(out[1][5]) - 0.25).abs() < 1e-4, "ray 1 bary v");

        // Ray 2: masked out -> miss
        assert_eq!(out[2][0], 0, "ray 2 must miss due to instance mask 0x02");

        // Ray 3: geometric miss -> miss
        assert_eq!(out[3][0], 0, "ray 3 must miss");
    }
}
