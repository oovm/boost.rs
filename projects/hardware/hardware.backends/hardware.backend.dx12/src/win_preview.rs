use super::*;
use std::mem::ManuallyDrop;
use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::*};

const DEPTH: DXGI_FORMAT = DXGI_FORMAT_D32_FLOAT;
const WORDS: usize = 56;
const STRIDE: u32 = 48;
const SHADOW_SIZE: u32 = 4096;
const MAX_LAYERS: u32 = 8;

#[derive(Clone)]
pub(super) struct Pipelines {
    root: ID3D12RootSignature,
    raster: ID3D12PipelineState,
    composite: ID3D12PipelineState,
    shadow: ID3D12PipelineState,
    background: ID3D12PipelineState,
    post: ID3D12PipelineState,
}

/// Post-transform triangle vertex with authored world-space normal and bottom-left UV.
#[derive(Clone, Copy, Debug)]
pub struct PreviewVertex {
    /// Homogeneous Direct3D clip position.
    pub clip: [f32; 4],
    /// World-space normal.
    pub normal: [f32; 3],
    /// Bottom-left surface UV.
    pub uv: [f32; 2],
    /// World-space position interpolated at the sample.
    pub world: [f32; 3],
}

/// Contiguous indexed triangles sharing one Toon surface.
#[derive(Clone, Debug)]
pub struct PreviewBatch {
    /// Index-buffer range, in scalar indices.
    pub indices: std::ops::Range<u32>,
    /// Linear base colour.
    pub base: [f32; 4],
    /// RGBA8 atlas descriptor (byte offset, width, height); zero width means absent.
    pub image: [u32; 3],
    /// 0: opaque; 1: cutout; 2: sorted alpha.
    pub alpha_mode: u32,
    /// Cutout threshold in linear alpha.
    pub cutoff: f32,
    /// Whether to show backs.
    pub double_sided: bool,
    /// Optional linear mask descriptor, same addressing as the base image.
    pub mask: [u32; 3],
    /// Channel to read from the mask, 0 to 3.
    pub mask_channel: u32,
    /// Linear tinted RGB, with w=1 to enable the override.
    pub patch_color: [f32; 4],
    /// Broad roughness, dielectric specular scale, narrow roughness and narrow weight.
    pub lobes: [f32; 4],
    /// Masked roughness/scale overrides (-1 means absent), metallic, face protection.
    pub surface: [f32; 4],
    /// Optional linear roughness texture followed by its channel.
    pub roughness_image: [u32; 4],
    /// Optional tangent-space normal atlas descriptor.
    pub normal_image: [u32; 3],
    /// Optional linear RG direction map; absence uses the authored UV V direction.
    pub hair_image: [u32; 3],
    /// V2 surface role: 0 neutral, 1 skin, 2 hair, 3 eye.
    pub role: u32,
    /// World-space authored forward axis for diffuse-only normals.
    pub forward: [f32; 3],
    /// Ordered, instance-local UV coverage operations for the new looks.
    pub regions: Vec<PreviewRegion>,
}

/// Resolved operation on one sampled surface region.
#[derive(Clone, Debug)]
pub struct PreviewRegion {
    /// Atlas offset, width, height, channel.
    pub mask: [u32; 4],
    /// Linear replacement RGB and enable flag.
    pub color: [f32; 4],
    /// Roughness replacement and specular scale (-1 means absent).
    pub response: [f32; 2],
    /// Narrow roughness, narrow weight, face protection and diffuse normal blend; -1 is absent.
    pub shape: [f32; 4],
    /// Linear diffuse RGB gain and enable flag.
    pub diffuse_tint: [f32; 4],
}

/// Offscreen Toon draw request. Texture bytes are straight RGBA8.
pub struct PreviewRequest<'a> {
    /// Target (width, height).
    pub size: [u32; 2],
    /// MSAA sample count; supports 1 for comparison and 4 for production.
    pub samples: u32,
    /// Linear clear colour.
    pub background: [f32; 4],
    /// Unit direction to the key light, followed by ambient strength.
    pub light: [f32; 4],
    /// 0 legacy, 1 authored Toon, 2 layered, 3 continuous.
    pub look: u32,
    /// Optional linear-light diagnostic channel (0 is beauty).
    pub diagnostic: u32,
    /// Render a directional key depth map and sample it with PCF.
    pub shadows: bool,
    /// V2 portrait surface evaluation.
    pub portrait: bool,
    /// Eye position or orthographic direction, with perspective flag in w.
    pub view: [f32; 4],
    /// Rectangle half-width and half-height, key irradiance scale, environment strength.
    pub studio: [f32; 4],
    /// Shadow tint plus rim strength.
    pub toon: [f32; 4],
    /// Band count, highlight RGB tint.
    pub accents: [f32; 4],
    /// Optional post-resolve bloom and inward silhouette width in pixels.
    pub post: [f32; 2],
    /// Triangle vertices.
    pub vertices: &'a [PreviewVertex],
    /// Triangle-list indices.
    pub indices: &'a [u32],
    /// Material draw ranges.
    pub batches: &'a [PreviewBatch],
    /// Base and mask images located by batch atlas descriptors.
    pub atlas: &'a [u8],
}

// A world-anchored, padded light frustum; camera motion cannot move the map.
fn fit_key_shadow(vertices: &[PreviewVertex], light: [f32; 4]) -> Result<[f32; 12]> {
    let dot = |a: [f32; 3], b: [f32; 3]| a.into_iter().zip(b).map(|(x,y)| x*y).sum::<f32>();
    let cross = |a: [f32; 3], b: [f32; 3]| [
        a[1]*b[2]-a[2]*b[1], a[2]*b[0]-a[0]*b[2], a[0]*b[1]-a[1]*b[0],
    ];
    let unit = |v: [f32; 3]| -> Result<[f32; 3]> {
        let d = dot(v,v).sqrt();
        if !d.is_finite() || d < 1e-8 { return Err(unsupported("Invalid shadow light direction")); }
        Ok(v.map(|x| x/d))
    };
    let key = unit([light[0],light[1],light[2]])?;
    let u = unit(cross(if key[1].abs() < 0.98 { [0.,1.,0.] } else { [1.,0.,0.] },key))?;
    let axes = [u,cross(key,u),key.map(|x| -x)];
    let mut matrix = [0.; 12];
    for (i, axis) in axes.into_iter().enumerate() {
        let (mut lo,mut hi) = (f32::INFINITY,f32::NEG_INFINITY);
        for vertex in vertices {
            let p = dot(axis,vertex.world);
            if !p.is_finite() { return Err(unsupported("Invalid shadow position")); }
            lo = lo.min(p);
            hi = hi.max(p);
        }
        let padding = (0.03*(hi-lo)).max(0.001);
        lo -= padding;
        hi += padding;
        let scale = (if i < 2 { 2. } else { 1. })/(hi-lo);
        for (j, v) in axis.into_iter().enumerate() { matrix[i*4+j] = v*scale; }
        matrix[i*4+3] = -lo*scale - if i < 2 { 1. } else { 0. };
    }
    Ok(matrix)
}

/// Resolved GPU readback, in linear RGBA.
pub struct PreviewFrame {
    /// Linear RGBA16, row-major and tightly packed. FP16 when `hdr` is set.
    pub rgba: Vec<u16>,
    /// Whether the channels are IEEE binary16 instead of UNORM.
    pub hdr: bool,
    /// Actual raster sample count.
    pub samples: u32,
    /// Submitted indexed draws.
    pub draws: u32,
    /// GPU time for raster, resolve and readback copy.
    pub gpu_micros: Option<f64>,
    /// Raster/composite, resolve, post, and readback-copy GPU microseconds.
    pub stages: Option<[f64; 4]>,
    /// Maximum composited layers scheduled before the overflow query.
    pub layers: u32,
}

fn unsupported(message: impl Into<String>) -> SchedulerError { map_backend_err(BackendError(message.into())) }

impl Dx12Backend {
    /// Name reported by the adapter used to create this device.
    pub fn adapter_name(&self) -> &str { &self.adapter_name }

    /// Runs a real indexed, UV-textured 3D Toon draw, with hardware depth and MSAA.
    ///
    /// Straight alpha layers are depth-peeled and mixed in linear colour at
    /// each sample. Opaque samples end their own peel.
    pub fn render_toon_preview(&mut self, request: &PreviewRequest<'_>) -> Result<PreviewFrame> {
        let [width, height] = request.size;
        let samples = request.samples;
        let hdr = request.look != 0;
        let color_format = if hdr { DXGI_FORMAT_R16G16B16A16_FLOAT } else { DXGI_FORMAT_R16G16B16A16_UNORM };
        let key = samples | (u32::from(hdr) << 8);
        if !(1..=4096).contains(&width) || !(1..=4096).contains(&height) || !matches!(samples, 1 | 4) {
            return Err(unsupported("D3D12 Toon requires 1..4096 pixels per axis and 1 or 4 samples"));
        }
        if request.vertices.is_empty() || request.indices.is_empty() || request.batches.is_empty()
            || request.atlas.len() > u32::MAX as usize || request.vertices.len() > (u32::MAX / STRIDE) as usize
            || request.indices.len() > (u32::MAX / 4) as usize
            || request.indices.iter().any(|&v| v as usize >= request.vertices.len()) {
            return Err(unsupported("Invalid D3D12 Toon vertex, index or atlas input"));
        }
        for batch in request.batches {
            if batch.indices.start >= batch.indices.end || batch.indices.end as usize > request.indices.len()
                || batch.indices.start % 3 != 0 || batch.indices.end % 3 != 0 || batch.alpha_mode > 2 || batch.mask_channel > 3 {
                return Err(unsupported("Invalid D3D12 Toon material or range"));
            }
            let [offset, w, h, channel] = batch.roughness_image;
            if channel > 3 || request.look > 3 || request.diagnostic > 12 || batch.regions.len() > 32
                || batch.regions.iter().any(|r| r.mask[3] > 3 || r.mask[1] == 0) {
                return Err(unsupported("Invalid D3D12 appearance input or more than 32 patches on a draw"));
            }
            for [offset, w, h] in [batch.image, batch.mask, [offset, w, h], batch.normal_image, batch.hair_image].into_iter()
                .chain(batch.regions.iter().map(|r| [r.mask[0],r.mask[1],r.mask[2]])) {
                let fits = (w as u64).checked_mul(h as u64).and_then(|n| n.checked_mul(4)).and_then(|n| n.checked_add(offset as u64));
                if w != 0 && (h == 0 || offset % 4 != 0 || fits.is_none_or(|end| end > request.atlas.len() as u64)) {
                    return Err(unsupported("D3D12 Toon image is outside the atlas"));
                }
            }
        }

        let mut vertices = Vec::with_capacity(request.vertices.len() * STRIDE as usize);
        for v in request.vertices {
            for f in v.clip.into_iter().chain(v.normal).chain(v.uv).chain(v.world) { vertices.extend(f.to_le_bytes()); }
        }
        let indices: Vec<u8> = request.indices.iter().flat_map(|v| v.to_le_bytes()).collect();
        // Keep texture addresses fixed. Append compact region records only if used.
        let mut extended = Vec::new();
        let mut region_offsets = vec![0; request.batches.len()];
        let mut material_offsets = vec![0; request.batches.len()];
        let mut shadow_offset = 0;
        let atlas = if request.shadows || request.portrait || request.batches.iter().any(|b| !b.regions.is_empty()) {
            extended.extend_from_slice(request.atlas);
            extended.resize(extended.len().next_multiple_of(4), 0);
            for (batch, offset) in request.batches.iter().zip(&mut region_offsets) {
                *offset = u32::try_from(extended.len()).map_err(|_| unsupported("Region table exceeds atlas addressing"))?;
                for r in &batch.regions {
                    for v in r.mask.into_iter().chain(r.color.map(f32::to_bits)).chain(r.response.map(f32::to_bits)).chain(r.shape.map(f32::to_bits)).chain(r.diffuse_tint.map(f32::to_bits)) {
                        extended.extend(v.to_le_bytes());
                    }
                }
            }
            if request.portrait {
                extended.resize(extended.len().max(4), 0);
                for (batch, offset) in request.batches.iter().zip(&mut material_offsets) {
                    *offset = u32::try_from(extended.len()).map_err(|_| unsupported("Material table exceeds atlas addressing"))?;
                    for word in batch.normal_image.into_iter().chain([batch.role])
                        .chain(batch.hair_image).chain([0]).chain(batch.forward.map(f32::to_bits)) {
                        extended.extend_from_slice(&word.to_le_bytes());
                    }
                }
            }
            if request.shadows {
                extended.resize(extended.len().max(4), 0);
                shadow_offset = u32::try_from(extended.len()).map_err(|_| unsupported("Shadow transform exceeds atlas addressing"))?;
                for value in fit_key_shadow(request.vertices, request.light)? {
                    extended.extend(value.to_le_bytes());
                }
            }
            if extended.len() > u32::MAX as usize { return Err(unsupported("Region table exceeds atlas addressing")); }
            &extended[..]
        } else if request.atlas.is_empty() {
            &[255; 4][..]
        } else { request.atlas };
        unsafe {
            if samples > 1 {
                for format in [color_format, DEPTH] {
                    let mut caps = D3D12_FEATURE_DATA_MULTISAMPLE_QUALITY_LEVELS {
                        Format: format, SampleCount: samples, Flags: D3D12_MULTISAMPLE_QUALITY_LEVELS_FLAG_NONE, NumQualityLevels: 0,
                    };
                    self.device.CheckFeatureSupport(D3D12_FEATURE_MULTISAMPLE_QUALITY_LEVELS, (&mut caps as *mut D3D12_FEATURE_DATA_MULTISAMPLE_QUALITY_LEVELS).cast(), size_of_val(&caps) as u32).map_err(dx_err)?;
                    if caps.NumQualityLevels == 0 { return Err(unsupported(format!("No {samples}x MSAA for DXGI format {format:?}"))); }
                }
            }
            let upload = |bytes: &[u8]| -> Result<ID3D12Resource> {
                let buffer = self.create_buffer(bytes.len(), D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_GENERIC_READ_UPLOAD(), D3D12_HEAP_FLAG_NONE)?;
                let mut ptr = std::ptr::null_mut();
                buffer.Map(0, None, Some(&mut ptr)).map_err(dx_err)?;
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast(), bytes.len());
                buffer.Unmap(0, None);
                Ok(buffer)
            };
            let vb = upload(&vertices)?;
            let ib = upload(&indices)?;
            let tex = upload(atlas)?;
            let desc = |format, flags, count| D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Width: width as u64, Height: height, DepthOrArraySize: 1, MipLevels: 1,
                Format: format, Flags: flags, SampleDesc: DXGI_SAMPLE_DESC { Count: count, Quality: 0 }, ..Default::default()
            };
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let target = |desc: &D3D12_RESOURCE_DESC, state| -> Result<ID3D12Resource> {
                let mut resource = None;
                self.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut resource).map_err(dx_err)?;
                resource.ok_or_else(|| dx_err_msg("D3D12 Toon target allocation returned null"))
            };
            let color_desc = desc(color_format, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, samples);
            let read_desc = desc(color_format, D3D12_RESOURCE_FLAG_NONE, 1);
            let color = target(&color_desc, D3D12_RESOURCE_STATE_RENDER_TARGET)?;
            let resolved = if samples > 1 { Some(target(&read_desc, D3D12_RESOURCE_STATE_RESOLVE_DEST)?) } else { None };
            let post_target = if request.post != [0.0; 2] {
                Some(target(&desc(color_format, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, 1), D3D12_RESOURCE_STATE_RENDER_TARGET)?)
            } else { None };
            let layers = if request.batches.iter().any(|b| b.alpha_mode == 2) { MAX_LAYERS } else { 1 };
            let depth_desc = desc(DXGI_FORMAT_R32_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, samples);
            let depth = [target(&depth_desc, D3D12_RESOURCE_STATE_DEPTH_WRITE)?, target(&depth_desc, D3D12_RESOURCE_STATE_DEPTH_WRITE)?];
            let layer = [target(&color_desc, D3D12_RESOURCE_STATE_RENDER_TARGET)?, target(&color_desc, D3D12_RESOURCE_STATE_RENDER_TARGET)?];
            let rtv_heap: ID3D12DescriptorHeap = self.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: 4, ..Default::default() }).map_err(dx_err)?;
            let dsv_heap: ID3D12DescriptorHeap = self.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_DSV, NumDescriptors: 3, ..Default::default() }).map_err(dx_err)?;
            let srv_heap: ID3D12DescriptorHeap = self.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 6, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, ..Default::default() }).map_err(dx_err)?;
            let rtv = rtv_heap.GetCPUDescriptorHandleForHeapStart();
            let rtv_step = self.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) as usize;
            let dsv_step = self.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_DSV) as usize;
            let srv_step = self.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            let layer_rtv = [1, 2].map(|i| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: rtv.ptr + rtv_step * i });
            let dsv_start = dsv_heap.GetCPUDescriptorHandleForHeapStart();
            let dsv = [0, 1].map(|i| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: dsv_start.ptr + dsv_step * i });
            let srv_start = srv_heap.GetCPUDescriptorHandleForHeapStart();
            let gpu_start = srv_heap.GetGPUDescriptorHandleForHeapStart();
            let tables = [0u64, 1].map(|i| D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu_start.ptr + u64::from(srv_step) * i * 2 });
            let shadow = if request.shadows {
                let mut sd = desc(DXGI_FORMAT_R32_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, 1);
                sd.Width = u64::from(SHADOW_SIZE);
                sd.Height = SHADOW_SIZE;
                Some(target(&sd, D3D12_RESOURCE_STATE_DEPTH_WRITE)?)
            } else { None };
            let shadow_dsv = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: dsv_start.ptr + dsv_step * 2 };
            if let Some(depth) = &shadow {
                self.device.CreateDepthStencilView(depth, Some(&D3D12_DEPTH_STENCIL_VIEW_DESC {
                    Format: DEPTH, ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2D, ..Default::default()
                }), shadow_dsv);
            }
            let mut shadow_srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32_FLOAT, ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, ..Default::default()
            };
            shadow_srv.Anonymous.Texture2D = D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() };
            self.device.CreateShaderResourceView(shadow.as_ref(), Some(&shadow_srv),
                D3D12_CPU_DESCRIPTOR_HANDLE { ptr: srv_start.ptr + srv_step as usize * 5 });
            self.device.CreateRenderTargetView(&color, None, rtv);
            let post_rtv = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: rtv.ptr + rtv_step*3 };
            if let Some(post_target) = &post_target {
                self.device.CreateRenderTargetView(post_target, None, post_rtv);
                let mut srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: color_format, Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D, ..Default::default()
                };
                srv.Anonymous.Texture2D = D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() };
                self.device.CreateShaderResourceView(resolved.as_ref().unwrap_or(&color), Some(&srv),
                    D3D12_CPU_DESCRIPTOR_HANDLE { ptr: srv_start.ptr + srv_step as usize*4 });
            }
            for i in 0..2 {
                self.device.CreateRenderTargetView(&layer[i], None, layer_rtv[i]);
                self.device.CreateDepthStencilView(&depth[i], Some(&D3D12_DEPTH_STENCIL_VIEW_DESC {
                    Format: DEPTH, ViewDimension: if samples > 1 { D3D12_DSV_DIMENSION_TEXTURE2DMS } else { D3D12_DSV_DIMENSION_TEXTURE2D }, ..Default::default()
                }), dsv[i]);
                for (j, (format, resource)) in [(DXGI_FORMAT_R32_FLOAT, &depth[i]), (color_format, &layer[i])].into_iter().enumerate() {
                    let mut view = D3D12_SHADER_RESOURCE_VIEW_DESC {
                        Format: format, Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                        ViewDimension: if samples > 1 { D3D12_SRV_DIMENSION_TEXTURE2DMS } else { D3D12_SRV_DIMENSION_TEXTURE2D }, ..Default::default()
                    };
                    if samples == 1 { view.Anonymous.Texture2D = D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() }; }
                    self.device.CreateShaderResourceView(resource, Some(&view), D3D12_CPU_DESCRIPTOR_HANDLE {
                        ptr: srv_start.ptr + srv_step as usize * (2 * i + j),
                    });
                }
            }
            let overflow = if layers > 1 {
                let mut query: Option<ID3D12QueryHeap> = None;
                self.device.CreateQueryHeap(&D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_OCCLUSION, Count: 1, NodeMask: 0 }, &mut query).map_err(dx_err)?;
                Some((query.ok_or_else(|| dx_err_msg("occlusion heap null"))?,
                    self.create_buffer(8, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_HEAP_FLAG_NONE)?))
            } else { None };
            let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            let mut total = 0;
            self.device.GetCopyableFootprints(&read_desc, 0, 1, 0, Some(&mut footprint), None, None, Some(&mut total));
            let read = self.create_buffer(total as usize, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_HEAP_FLAG_NONE)?;
            let timing = if let Ok(frequency) = self.queue.GetTimestampFrequency() {
                let mut query: Option<ID3D12QueryHeap> = None;
                self.device.CreateQueryHeap(&D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: 5, NodeMask: 0 }, &mut query).map_err(dx_err)?;
                let stamps = self.create_buffer(40, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_HEAP_FLAG_NONE)?;
                Some((frequency, query.ok_or_else(|| dx_err_msg("timestamp heap null"))?, stamps))
            } else { None };
            let pipeline = if let Some(pair) = self.preview_pipelines.get(&key) {
                pair.clone()
            } else {
                let pair = self.preview_pipeline(samples, color_format)?;
                self.preview_pipelines.insert(key, pair.clone());
                pair
            };
            self.allocator.Reset().map_err(dx_err)?;
            let list: ID3D12GraphicsCommandList = self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &self.allocator, &pipeline.raster).map_err(dx_err)?;
            if let Some((_, query, _)) = &timing { list.EndQuery(query, D3D12_QUERY_TYPE_TIMESTAMP, 0); }
            list.ClearRenderTargetView(rtv, &[0.0; 4], None);
            list.RSSetViewports(&[D3D12_VIEWPORT { Width: width as f32, Height: height as f32, MaxDepth: 1.0, ..Default::default() }]);
            list.RSSetScissorRects(&[RECT { left: 0, top: 0, right: width as i32, bottom: height as i32 }]);
            list.SetGraphicsRootSignature(&pipeline.root);
            list.SetDescriptorHeaps(&[Some(srv_heap.clone())]);
            list.SetGraphicsRootShaderResourceView(1, tex.GetGPUVirtualAddress());
            list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            list.IASetVertexBuffers(0, Some(&[D3D12_VERTEX_BUFFER_VIEW { BufferLocation: vb.GetGPUVirtualAddress(), SizeInBytes: vertices.len() as u32, StrideInBytes: STRIDE }]));
            list.IASetIndexBuffer(Some(&D3D12_INDEX_BUFFER_VIEW { BufferLocation: ib.GetGPUVirtualAddress(), SizeInBytes: indices.len() as u32, Format: DXGI_FORMAT_R32_UINT }));
            if let Some(depth) = &shadow {
                list.SetPipelineState(&pipeline.shadow);
                list.RSSetViewports(&[D3D12_VIEWPORT { Width: SHADOW_SIZE as f32, Height: SHADOW_SIZE as f32, MaxDepth: 1.0, ..Default::default() }]);
                list.RSSetScissorRects(&[RECT { left: 0, top: 0, right: SHADOW_SIZE as i32, bottom: SHADOW_SIZE as i32 }]);
                list.ClearDepthStencilView(shadow_dsv, D3D12_CLEAR_FLAG_DEPTH, 1.0, 0, None);
                list.OMSetRenderTargets(0, None, false, Some(&shadow_dsv));
                for batch in request.batches {
                    let mut words = [0u32; WORDS];
                    words[..4].copy_from_slice(&batch.base.map(f32::to_bits));
                    words[4..7].copy_from_slice(&batch.image);
                    words[7] = batch.alpha_mode;
                    words[15] = batch.cutoff.to_bits();
                    words[55] = shadow_offset;
                    list.SetGraphicsRoot32BitConstants(0, WORDS as u32, words.as_ptr().cast(), 0);
                    list.DrawIndexedInstanced(batch.indices.end - batch.indices.start, 1, batch.indices.start, 0, 0);
                }
                transition(&list, depth, D3D12_RESOURCE_STATE_DEPTH_WRITE, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
                list.RSSetViewports(&[D3D12_VIEWPORT { Width: width as f32, Height: height as f32, MaxDepth: 1.0, ..Default::default() }]);
                list.RSSetScissorRects(&[RECT { left: 0, top: 0, right: width as i32, bottom: height as i32 }]);
            }
            list.SetGraphicsRootDescriptorTable(4, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu_start.ptr + u64::from(srv_step)*5 });
            // Ping-pong layers keep the previous sample's depth and opacity
            // readable while the depth test selects the next nearest sample.
            let passes = layers + u32::from(overflow.is_some());
            // Bind a legal SRV table even during the first layer, which does not read it.
            transition(&list, &layer[1], D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
            transition(&list, &depth[1], D3D12_RESOURCE_STATE_DEPTH_WRITE, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
            for peel in 0..passes {
                let current = (peel % 2) as usize;
                let previous = 1 - current;
                if peel > 0 {
                    transition(&list, &layer[current], D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_RENDER_TARGET);
                    transition(&list, &depth[current], D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_DEPTH_WRITE);
                }
                list.ClearRenderTargetView(layer_rtv[current], &[0.0; 4], None);
                list.ClearDepthStencilView(dsv[current], D3D12_CLEAR_FLAG_DEPTH, 1.0, 0, None);
                list.OMSetRenderTargets(1, Some(&layer_rtv[current]), false, Some(&dsv[current]));
                list.SetGraphicsRootDescriptorTable(2, tables[previous]);
                list.SetPipelineState(&pipeline.raster);
                if peel == layers && let Some((query, _)) = &overflow {
                    list.BeginQuery(query, D3D12_QUERY_TYPE_BINARY_OCCLUSION, 0);
                }
                for ((batch, &region_offset), &material_offset) in request.batches.iter().zip(&region_offsets).zip(&material_offsets) {
                    let mut words = [0u32; WORDS];
                    words[..4].copy_from_slice(&batch.base.map(f32::to_bits));
                    words[4..7].copy_from_slice(&batch.image);
                    words[7] = batch.alpha_mode | (u32::from(batch.double_sided) << 2) | (u32::from(peel > 0) << 3);
                    words[8..12].copy_from_slice(&request.light.map(f32::to_bits));
                    words[12] = material_offset;
                    words[15] = batch.cutoff.to_bits();
                    words[16..19].copy_from_slice(&batch.mask);
                    words[19] = batch.mask_channel;
                    words[20..24].copy_from_slice(&batch.patch_color.map(f32::to_bits));
                    words[24..28].copy_from_slice(&batch.lobes.map(f32::to_bits));
                    words[28..32].copy_from_slice(&batch.surface.map(f32::to_bits));
                    words[32..36].copy_from_slice(&batch.roughness_image);
                    words[36..40].copy_from_slice(&request.view.map(f32::to_bits));
                    words[40..44].copy_from_slice(&request.studio.map(f32::to_bits));
                    words[44..48].copy_from_slice(&request.toon.map(f32::to_bits));
                    words[48..52].copy_from_slice(&request.accents.map(f32::to_bits));
                    words[52] = request.look | (request.diagnostic << 8);
                    words[55] = shadow_offset;
                    words[53] = region_offset;
                    words[54] = batch.regions.len() as u32;
                    list.SetGraphicsRoot32BitConstants(0, WORDS as u32, words.as_ptr().cast(), 0);
                    list.DrawIndexedInstanced(batch.indices.end - batch.indices.start, 1, batch.indices.start, 0, 0);
                }
                if peel == layers && let Some((query, read)) = &overflow {
                    list.EndQuery(query, D3D12_QUERY_TYPE_BINARY_OCCLUSION, 0);
                    list.ResolveQueryData(query, D3D12_QUERY_TYPE_BINARY_OCCLUSION, 0, 1, read, 0);
                    break;
                }
                transition(&list, &layer[current], D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
                transition(&list, &depth[current], D3D12_RESOURCE_STATE_DEPTH_WRITE, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
                list.OMSetRenderTargets(1, Some(&rtv), false, None);
                list.SetGraphicsRootDescriptorTable(2, tables[current]);
                list.SetPipelineState(&pipeline.composite);
                list.DrawInstanced(3, 1, 0, 0);
            }
            list.OMSetRenderTargets(1, Some(&rtv), false, None);
            list.SetPipelineState(&pipeline.background);
            list.SetGraphicsRoot32BitConstants(0, 4, request.background.as_ptr().cast(), 0);
            list.DrawInstanced(3, 1, 0, 0);
            if let Some((_, query, _)) = &timing { list.EndQuery(query, D3D12_QUERY_TYPE_TIMESTAMP, 1); }
            let source = if let Some(resolved) = &resolved {
                transition(&list, &color, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_RESOLVE_SOURCE);
                list.ResolveSubresource(resolved, 0, &color, 0, color_format);
                transition(&list, resolved, D3D12_RESOURCE_STATE_RESOLVE_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE);
                resolved
            } else {
                transition(&list, &color, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE);
                &color
            };
            if let Some((_, query, _)) = &timing { list.EndQuery(query, D3D12_QUERY_TYPE_TIMESTAMP, 2); }
            let source = if let Some(post_target) = &post_target {
                transition(&list, source, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
                list.OMSetRenderTargets(1, Some(&post_rtv), false, None);
                list.SetPipelineState(&pipeline.post);
                list.SetGraphicsRootDescriptorTable(3, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu_start.ptr + u64::from(srv_step)*4 });
                let [bloom, outline] = request.post;
                let post = [bloom,outline,0.0,0.0];
                list.SetGraphicsRoot32BitConstants(0, 4, post.as_ptr().cast(), 0);
                list.DrawInstanced(3, 1, 0, 0);
                transition(&list, post_target, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE);
                post_target
            } else { source };
            if let Some((_, query, _)) = &timing { list.EndQuery(query, D3D12_QUERY_TYPE_TIMESTAMP, 3); }
            let src = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(source.clone())), Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let dst = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(read.clone())), Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
            };
            list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
            // These copy locations need borrowed COM pointers; balance the
            // temporary references created for the Windows union wrappers.
            drop(ManuallyDrop::into_inner(src.pResource));
            drop(ManuallyDrop::into_inner(dst.pResource));
            if let Some((_, query, stamps)) = &timing {
                list.EndQuery(query, D3D12_QUERY_TYPE_TIMESTAMP, 4);
                list.ResolveQueryData(query, D3D12_QUERY_TYPE_TIMESTAMP, 0, 5, stamps, 0);
            }
            list.Close().map_err(dx_err)?;
            self.queue.ExecuteCommandLists(&[Some(list.cast().map_err(dx_err)?)]);
            self.signal_fence()?;
            if let Some((_, read)) = &overflow {
                let mut ptr = std::ptr::null_mut();
                read.Map(0, None, Some(&mut ptr)).map_err(dx_err)?;
                let exceeded = *ptr.cast::<u64>() != 0;
                read.Unmap(0, None);
                if exceeded { return Err(unsupported(format!("D3D12 Toon transparency exceeds {MAX_LAYERS} layers"))); }
            }
            let mut ptr = std::ptr::null_mut();
            read.Map(0, None, Some(&mut ptr)).map_err(dx_err)?;
            let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
            for y in 0..height as usize {
                let row = ptr.cast::<u8>().add(y * footprint.Footprint.RowPitch as usize);
                rgba.extend_from_slice(std::slice::from_raw_parts(row.cast(), width as usize * 4));
            }
            read.Unmap(0, None);
            let stages = timing.and_then(|(frequency, _, stamps)| {
                if frequency == 0 { return None; }
                let mut ptr = std::ptr::null_mut();
                stamps.Map(0, None, Some(&mut ptr)).ok()?;
                let ticks = std::slice::from_raw_parts(ptr.cast::<u64>(), 5);
                let times = std::array::from_fn(|i| ticks[i+1].saturating_sub(ticks[i]) as f64 * 1.0e6 / frequency as f64);
                stamps.Unmap(0, None);
                Some(times)
            });
            Ok(PreviewFrame { rgba, hdr, samples, draws: request.batches.len() as u32 * passes,
                gpu_micros: stages.map(|times| times.into_iter().sum()), stages, layers })
        }
    }

    unsafe fn preview_pipeline(&self, samples: u32, color_format: DXGI_FORMAT) -> Result<Pipelines> {
        let vs = include_bytes!(concat!(env!("OUT_DIR"), "/preview.vs"));
        let ps: &[u8] = if samples > 1 { include_bytes!(concat!(env!("OUT_DIR"), "/preview.msps")) } else { include_bytes!(concat!(env!("OUT_DIR"), "/preview.ps")) };
        let mix: &[u8] = if samples > 1 { include_bytes!(concat!(env!("OUT_DIR"), "/preview.msmix")) } else { include_bytes!(concat!(env!("OUT_DIR"), "/preview.mix")) };
        let fullscreen = include_bytes!(concat!(env!("OUT_DIR"), "/preview.fullscreen"));
        let bg = include_bytes!(concat!(env!("OUT_DIR"), "/preview.background"));
        let post = include_bytes!(concat!(env!("OUT_DIR"), "/preview.post"));
        let bytecode = |bytes: &[u8]| D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() };
        unsafe {
            let range = D3D12_DESCRIPTOR_RANGE { RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV, NumDescriptors: 2, BaseShaderRegister: 1, ..Default::default() };
            let table = D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE, ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
                Anonymous: D3D12_ROOT_PARAMETER_0 { DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE { NumDescriptorRanges: 1, pDescriptorRanges: &range } },
            };
            let post_range = D3D12_DESCRIPTOR_RANGE { NumDescriptors: 1, BaseShaderRegister: 3, ..range };
            let post_table = D3D12_ROOT_PARAMETER {
                Anonymous: D3D12_ROOT_PARAMETER_0 { DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE { NumDescriptorRanges: 1, pDescriptorRanges: &post_range } },
                ..table
            };
            let shadow_range = D3D12_DESCRIPTOR_RANGE { BaseShaderRegister: 4, ..post_range };
            let shadow_table = D3D12_ROOT_PARAMETER {
                Anonymous: D3D12_ROOT_PARAMETER_0 { DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE { NumDescriptorRanges: 1, pDescriptorRanges: &shadow_range } },
                ..table
            };
            let params = [root_constants(0, WORDS as u32), root_srv(0), table, post_table, shadow_table];
            let root_desc = D3D12_ROOT_SIGNATURE_DESC { NumParameters: params.len() as u32, pParameters: params.as_ptr(), Flags: D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT, ..Default::default() };
            let mut blob = None;
            D3D12SerializeRootSignature(&root_desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None).map_err(dx_err)?;
            let blob = blob.ok_or_else(|| dx_err_msg("D3D12 Toon root serialization returned null"))?;
            let root: ID3D12RootSignature = self.device.CreateRootSignature(0, std::slice::from_raw_parts(blob.GetBufferPointer().cast(), blob.GetBufferSize())).map_err(dx_err)?;
            let input = [
                (c"POSITION", DXGI_FORMAT_R32G32B32A32_FLOAT, 0),
                (c"NORMAL", DXGI_FORMAT_R32G32B32_FLOAT, 16),
                (c"TEXCOORD", DXGI_FORMAT_R32G32_FLOAT, 28),
                (c"WORLD", DXGI_FORMAT_R32G32B32_FLOAT, 36),
            ].map(|(name, format, offset)| D3D12_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(name.as_ptr().cast()), Format: format, AlignedByteOffset: offset, ..Default::default()
            });
            let mut targets = [DXGI_FORMAT_UNKNOWN; 8];
            targets[0] = color_format;
            let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: ManuallyDrop::new(Some(root.clone())),
                VS: bytecode(vs),
                PS: bytecode(ps),
                InputLayout: D3D12_INPUT_LAYOUT_DESC { pInputElementDescs: input.as_ptr(), NumElements: input.len() as u32 },
                BlendState: D3D12_BLEND_DESC::default(),
                SampleMask: u32::MAX,
                RasterizerState: D3D12_RASTERIZER_DESC { FillMode: D3D12_FILL_MODE_SOLID, CullMode: D3D12_CULL_MODE_NONE, FrontCounterClockwise: true.into(), DepthClipEnable: true.into(), MultisampleEnable: (samples > 1).into(), ..Default::default() },
                DepthStencilState: D3D12_DEPTH_STENCIL_DESC { DepthEnable: true.into(), DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ALL, DepthFunc: D3D12_COMPARISON_FUNC_LESS, ..Default::default() },
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE, NumRenderTargets: 1, RTVFormats: targets, DSVFormat: DEPTH,
                SampleDesc: DXGI_SAMPLE_DESC { Count: samples, Quality: 0 }, ..Default::default()
            };
            desc.BlendState.RenderTarget[0].RenderTargetWriteMask = 15;
            desc.BlendState.RenderTarget[0].LogicOp = D3D12_LOGIC_OP_NOOP;
            let raster = self.device.CreateGraphicsPipelineState(&desc).map_err(dx_err);
            desc.VS = bytecode(include_bytes!(concat!(env!("OUT_DIR"), "/preview.shadowvs")));
            desc.PS = bytecode(include_bytes!(concat!(env!("OUT_DIR"), "/preview.shadowps")));
            desc.SampleDesc.Count = 1;
            desc.RasterizerState.MultisampleEnable = false.into();
            desc.RasterizerState.DepthBias = 4;
            desc.RasterizerState.SlopeScaledDepthBias = 1.0;
            desc.NumRenderTargets = 0;
            desc.RTVFormats = [DXGI_FORMAT_UNKNOWN; 8];
            let shadow = self.device.CreateGraphicsPipelineState(&desc).map_err(dx_err);
            desc.SampleDesc.Count = samples;
            desc.RasterizerState.MultisampleEnable = (samples > 1).into();
            desc.RasterizerState.DepthBias = 0;
            desc.RasterizerState.SlopeScaledDepthBias = 0.0;
            desc.NumRenderTargets = 1;
            desc.RTVFormats = targets;
            desc.VS = bytecode(fullscreen);
            desc.PS = bytecode(mix);
            desc.InputLayout = D3D12_INPUT_LAYOUT_DESC::default();
            desc.DepthStencilState = D3D12_DEPTH_STENCIL_DESC::default();
            desc.DSVFormat = DXGI_FORMAT_UNKNOWN;
            let blend = &mut desc.BlendState.RenderTarget[0];
            blend.BlendEnable = true.into();
            blend.SrcBlend = D3D12_BLEND_INV_DEST_ALPHA;
            blend.DestBlend = D3D12_BLEND_ONE;
            blend.BlendOp = D3D12_BLEND_OP_ADD;
            blend.SrcBlendAlpha = D3D12_BLEND_INV_DEST_ALPHA;
            blend.DestBlendAlpha = D3D12_BLEND_ONE;
            blend.BlendOpAlpha = D3D12_BLEND_OP_ADD;
            let composite = self.device.CreateGraphicsPipelineState(&desc).map_err(dx_err);
            desc.PS = bytecode(bg);
            let background = self.device.CreateGraphicsPipelineState(&desc).map_err(dx_err);
            desc.PS = bytecode(post);
            desc.SampleDesc = DXGI_SAMPLE_DESC { Count: 1, Quality: 0 };
            desc.BlendState.RenderTarget[0].BlendEnable = false.into();
            let post = self.device.CreateGraphicsPipelineState(&desc).map_err(dx_err);
            ManuallyDrop::drop(&mut desc.pRootSignature);
            Ok(Pipelines { root, raster: raster?, shadow: shadow?, composite: composite?, background: background?, post: post? })
        }
    }
}
