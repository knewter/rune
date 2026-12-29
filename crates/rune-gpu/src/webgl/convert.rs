//! Rune's descriptor types as `wgpu`'s, and back. Every conversion names each variant, so a type
//! that gains one on either side stops compiling here instead of drawing wrongly.

use crate::types as r;
use wgpu as g;

/// Unit enums with the same variants on both sides: `to_*` gives `wgpu`'s, `from_*` Rune's.
macro_rules! same_enum {
    ($(#[$m:meta])* $to:ident, $from:ident, $ty:ident { $($v:ident),* $(,)? }) => {
        $(#[$m])*
        pub(super) const fn $to(v: r::$ty) -> g::$ty { match v { $(r::$ty::$v => g::$ty::$v,)* } }
        $(#[$m])*
        #[allow(dead_code)]
        pub(super) const fn $from(v: g::$ty) -> r::$ty { match v { $(g::$ty::$v => r::$ty::$v,)* } }
    };
    ($to:ident, $ty:ident { $($v:ident),* $(,)? }) => {
        pub(super) const fn $to(v: r::$ty) -> g::$ty { match v { $(r::$ty::$v => g::$ty::$v,)* } }
    };
}

same_enum!(vertex_format, VertexFormat {
    Uint8, Uint8x2, Uint8x4, Sint8, Sint8x2, Sint8x4, Unorm8, Unorm8x2, Unorm8x4, Snorm8,
    Snorm8x2, Snorm8x4, Uint16, Uint16x2, Uint16x4, Sint16, Sint16x2, Sint16x4, Unorm16,
    Unorm16x2, Unorm16x4, Snorm16, Snorm16x2, Snorm16x4, Float16, Float16x2, Float16x4, Float32,
    Float32x2, Float32x3, Float32x4, Uint32, Uint32x2, Uint32x3, Uint32x4, Sint32, Sint32x2,
    Sint32x3, Sint32x4, Float64, Float64x2, Float64x3, Float64x4, Unorm10_10_10_2, Unorm8x4Bgra
});
same_enum!(step_mode, VertexStepMode { Vertex, Instance });
same_enum!(index_format, IndexFormat { Uint16, Uint32 });
same_enum!(blend_factor, BlendFactor {
    Zero, One, Src, OneMinusSrc, SrcAlpha, OneMinusSrcAlpha, Dst, OneMinusDst, DstAlpha,
    OneMinusDstAlpha, SrcAlphaSaturated, Constant, OneMinusConstant, Src1, OneMinusSrc1, Src1Alpha,
    OneMinusSrc1Alpha,
});
same_enum!(blend_operation, BlendOperation { Add, Subtract, ReverseSubtract, Min, Max });
same_enum!(compare, CompareFunction { Never, Less, Equal, LessEqual, Greater, NotEqual, GreaterEqual, Always });
same_enum!(stencil_operation, StencilOperation {
    Keep, Zero, Replace, Invert, IncrementClamp, DecrementClamp, IncrementWrap, DecrementWrap,
});
same_enum!(topology, PrimitiveTopology { PointList, LineList, LineStrip, TriangleList, TriangleStrip });
same_enum!(front_face, FrontFace { Ccw, Cw });
same_enum!(face, Face { Front, Back });
same_enum!(polygon_mode, PolygonMode { Fill, Line, Point });
same_enum!(sampler_type, SamplerBindingType { Filtering, NonFiltering, Comparison });
same_enum!(storage_access, StorageTextureAccess { WriteOnly, ReadOnly, ReadWrite, Atomic });
same_enum!(dimension, TextureDimension { D1, D2, D3 });
same_enum!(view_dimension, TextureViewDimension { D1, D2, D2Array, Cube, CubeArray, D3 });
same_enum!(aspect, TextureAspect { All, StencilOnly, DepthOnly, Plane0, Plane1, Plane2 });
same_enum!(address_mode, AddressMode { ClampToEdge, Repeat, MirrorRepeat, ClampToBorder });
same_enum!(filter, FilterMode { Nearest, Linear });
same_enum!(mipmap_filter, MipmapFilterMode { Nearest, Linear });
same_enum!(border_color, SamplerBorderColor { TransparentBlack, OpaqueBlack, OpaqueWhite, Zero });
same_enum!(store_op, StoreOp { Store, Discard });
same_enum!(power_preference, PowerPreference { None, LowPower, HighPerformance });
same_enum!(query_type, QueryType { Occlusion, Timestamp });
same_enum!(image_color_space, PredefinedColorSpace { Srgb, DisplayP3 });
same_enum!(map_mode, MapMode { Read, Write });
same_enum!(present_mode, from_present_mode, PresentMode { AutoVsync, AutoNoVsync, Fifo, FifoRelaxed, Immediate, Mailbox });
same_enum!(alpha_mode, from_alpha_mode, CompositeAlphaMode { Auto, Opaque, PreMultiplied, PostMultiplied, Inherit });
same_enum!(surface_color_space, SurfaceColorSpace {
    Auto, Srgb, ExtendedSrgbLinear, DisplayP3, Bt2100Pq, Bt2100Hlg, ExtendedSrgb, ExtendedDisplayP3,
});
same_enum!(astc_block, from_astc_block, AstcBlock {
    B4x4, B5x4, B5x5, B6x5, B6x6, B8x5, B8x6, B8x8, B10x5, B10x6, B10x8, B10x10, B12x10, B12x12,
});
same_enum!(astc_channel, from_astc_channel, AstcChannel { Unorm, UnormSrgb, Hdr });

macro_rules! texture_formats {
    ($($v:ident),* $(,)?) => {
        pub(super) const fn format(v: r::TextureFormat) -> g::TextureFormat {
            match v {
                $(r::TextureFormat::$v => g::TextureFormat::$v,)*
                r::TextureFormat::Astc { block, channel } => g::TextureFormat::Astc {
                    block: astc_block(block),
                    channel: astc_channel(channel),
                },
                // Packed video, which only a native device offers (`FEATURES` names neither).
                r::TextureFormat::AYUV | r::TextureFormat::Y410 => {
                    panic!("WebGL2 has no packed 4:4:4 video texture")
                }
            }
        }
        pub(super) const fn from_format(v: g::TextureFormat) -> r::TextureFormat {
            match v {
                $(g::TextureFormat::$v => r::TextureFormat::$v,)*
                g::TextureFormat::Astc { block, channel } => r::TextureFormat::Astc {
                    block: from_astc_block(block),
                    channel: from_astc_channel(channel),
                },
            }
        }
    };
}
texture_formats! {
    R8Unorm, R8Snorm, R8Uint, R8Sint, R16Uint, R16Sint, R16Unorm, R16Snorm, R16Float, Rg8Unorm,
    Rg8Snorm, Rg8Uint, Rg8Sint, R32Uint, R32Sint, R32Float, Rg16Uint, Rg16Sint, Rg16Unorm,
    Rg16Snorm, Rg16Float, Rgba8Unorm, Rgba8UnormSrgb, Rgba8Snorm, Rgba8Uint, Rgba8Sint,
    Bgra8Unorm, Bgra8UnormSrgb, Rgb9e5Ufloat, Rgb10a2Uint, Rgb10a2Unorm, Rg11b10Ufloat, R64Uint,
    Rg32Uint, Rg32Sint, Rg32Float, Rgba16Uint, Rgba16Sint, Rgba16Unorm, Rgba16Snorm,
    Rgba16Float, Rgba32Uint, Rgba32Sint, Rgba32Float, Stencil8, Depth16Unorm, Depth24Plus,
    Depth24PlusStencil8, Depth32Float, Depth32FloatStencil8, NV12, P010, Bc1RgbaUnorm,
    Bc1RgbaUnormSrgb, Bc2RgbaUnorm, Bc2RgbaUnormSrgb, Bc3RgbaUnorm, Bc3RgbaUnormSrgb, Bc4RUnorm,
    Bc4RSnorm, Bc5RgUnorm, Bc5RgSnorm, Bc6hRgbUfloat, Bc6hRgbFloat, Bc7RgbaUnorm,
    Bc7RgbaUnormSrgb, Etc2Rgb8Unorm, Etc2Rgb8UnormSrgb, Etc2Rgb8A1Unorm, Etc2Rgb8A1UnormSrgb,
    Etc2Rgba8Unorm, Etc2Rgba8UnormSrgb, EacR11Unorm, EacR11Snorm, EacRg11Unorm, EacRg11Snorm
}

macro_rules! limits {
    ($($f:ident),* $(,)?) => {
        /// What a device is asked for: Rune's limits over WebGL2's own, whose other fields (ray
        /// tracing, binding arrays) stay at nothing.
        pub(super) fn limits(l: &r::Limits) -> g::Limits {
            g::Limits { $($f: l.$f,)* ..g::Limits::downlevel_webgl2_defaults() }
        }
        pub(super) fn from_limits(l: &g::Limits) -> r::Limits {
            r::Limits { $($f: l.$f,)* }
        }
    };
}
limits! {
    max_texture_dimension_1d, max_texture_dimension_2d, max_texture_dimension_3d,
    max_texture_array_layers, max_bind_groups, max_bind_groups_plus_vertex_buffers,
    max_bindings_per_bind_group, max_dynamic_uniform_buffers_per_pipeline_layout,
    max_dynamic_storage_buffers_per_pipeline_layout, max_sampled_textures_per_shader_stage,
    max_samplers_per_shader_stage, max_storage_buffers_per_shader_stage,
    max_storage_textures_per_shader_stage, max_uniform_buffers_per_shader_stage,
    max_uniform_buffer_binding_size, max_storage_buffer_binding_size, max_vertex_buffers,
    max_buffer_size, max_vertex_attributes, max_vertex_buffer_array_stride,
    max_inter_stage_shader_variables, min_uniform_buffer_offset_alignment,
    min_storage_buffer_offset_alignment, max_color_attachments,
    max_color_attachment_bytes_per_sample, max_compute_workgroup_storage_size,
    max_compute_invocations_per_workgroup, max_compute_workgroup_size_x,
    max_compute_workgroup_size_y, max_compute_workgroup_size_z,
    max_compute_workgroups_per_dimension, max_immediate_size, max_non_sampler_bindings,
    max_multiview_view_count
}

macro_rules! features {
    ($($f:ident),* $(,)?) => {
        /// Only what WebGL2 can have: a feature named nowhere here is never offered nor asked for.
        const FEATURES: &[(r::Features, g::Features)] = &[$((r::Features::$f, g::Features::$f),)*];
    };
}
features! {
    DEPTH_CLIP_CONTROL, DEPTH32FLOAT_STENCIL8, TEXTURE_COMPRESSION_BC,
    TEXTURE_COMPRESSION_BC_SLICED_3D, TEXTURE_COMPRESSION_ETC2, TEXTURE_COMPRESSION_ASTC,
    TEXTURE_COMPRESSION_ASTC_SLICED_3D, INDIRECT_FIRST_INSTANCE, RG11B10UFLOAT_RENDERABLE,
    BGRA8UNORM_STORAGE, FLOAT32_FILTERABLE, FLOAT32_BLENDABLE, DUAL_SOURCE_BLENDING,
    CLIP_DISTANCES, IMMEDIATES, PRIMITIVE_INDEX, TEXTURE_FORMAT_16BIT_NORM,
    TEXTURE_COMPRESSION_ASTC_HDR, POLYGON_MODE_LINE, POLYGON_MODE_POINT, CLEAR_TEXTURE,
    MULTIVIEW, VERTEX_ATTRIBUTE_64BIT
}

pub(super) fn features(f: r::Features) -> g::Features {
    FEATURES.iter().filter(|(ours, _)| f.contains(*ours)).fold(g::Features::empty(), |all, (_, theirs)| all | *theirs)
}

pub(super) fn from_features(f: g::Features) -> r::Features {
    FEATURES.iter().filter(|(_, theirs)| f.contains(*theirs)).fold(r::Features::empty(), |all, (ours, _)| all | *ours)
}

// Rune took these sets' bits from `wgpu-types`; the assertions keep it so.
macro_rules! same_bits {
    ($fn:ident, $ty:ident { $($f:ident),* $(,)? }) => {
        const _: () = { $(assert!(r::$ty::$f.bits() == g::$ty::$f.bits());)* };
        pub(super) const fn $fn(v: r::$ty) -> g::$ty { g::$ty::from_bits_truncate(v.bits()) }
    };
}
same_bits!(buffer_usages, BufferUsages {
    MAP_READ, MAP_WRITE, COPY_SRC, COPY_DST, INDEX, VERTEX, UNIFORM, STORAGE, INDIRECT, QUERY_RESOLVE,
});
same_bits!(texture_usages, TextureUsages {
    COPY_SRC, COPY_DST, TEXTURE_BINDING, STORAGE_BINDING, RENDER_ATTACHMENT, TRANSIENT_ATTACHMENT, STORAGE_ATOMIC,
});
same_bits!(stages, ShaderStages { VERTEX, FRAGMENT, COMPUTE });
same_bits!(color_writes, ColorWrites { RED, GREEN, BLUE, ALPHA });

pub(super) const fn from_texture_usages(v: g::TextureUsages) -> r::TextureUsages {
    r::TextureUsages::from_bits_truncate(v.bits())
}

pub(super) fn from_format_features(v: g::TextureFormatFeatures) -> r::TextureFormatFeatures {
    use g::TextureFormatFeatureFlags as G;
    use r::TextureFormatFeatureFlags as R;
    let flags = [
        (G::FILTERABLE, R::FILTERABLE),
        (G::MULTISAMPLE_X2, R::MULTISAMPLE_X2),
        (G::MULTISAMPLE_X4, R::MULTISAMPLE_X4),
        (G::MULTISAMPLE_X8, R::MULTISAMPLE_X8),
        (G::MULTISAMPLE_X16, R::MULTISAMPLE_X16),
        (G::MULTISAMPLE_RESOLVE, R::MULTISAMPLE_RESOLVE),
        (G::STORAGE_READ_ONLY, R::STORAGE_READ_ONLY),
        (G::STORAGE_WRITE_ONLY, R::STORAGE_WRITE_ONLY),
        (G::STORAGE_READ_WRITE, R::STORAGE_READ_WRITE),
        (G::STORAGE_ATOMIC, R::STORAGE_ATOMIC),
        (G::BLENDABLE, R::BLENDABLE),
    ];
    r::TextureFormatFeatures {
        allowed_usages: from_texture_usages(v.allowed_usages),
        flags: flags.iter().filter(|(theirs, _)| v.flags.contains(*theirs)).fold(R::empty(), |all, (_, ours)| all | *ours),
    }
}

pub(super) const fn color(c: r::Color) -> g::Color {
    g::Color { r: c.r, g: c.g, b: c.b, a: c.a }
}

pub(super) const fn extent(e: r::Extent3d) -> g::Extent3d {
    g::Extent3d { width: e.width, height: e.height, depth_or_array_layers: e.depth_or_array_layers }
}

pub(super) const fn origin(o: r::Origin3d) -> g::Origin3d {
    g::Origin3d { x: o.x, y: o.y, z: o.z }
}

pub(super) const fn copy_layout(l: r::TexelCopyBufferLayout) -> g::TexelCopyBufferLayout {
    g::TexelCopyBufferLayout { offset: l.offset, bytes_per_row: l.bytes_per_row, rows_per_image: l.rows_per_image }
}

pub(super) fn load_op<V, W>(op: r::LoadOp<V>, clear: impl FnOnce(V) -> W) -> g::LoadOp<W> {
    match op {
        r::LoadOp::Clear(v) => g::LoadOp::Clear(clear(v)),
        // What the pass does not care about may as well be what is there.
        r::LoadOp::Load | r::LoadOp::DontCare(_) => g::LoadOp::Load,
    }
}

pub(super) fn operations<V, W>(ops: r::Operations<V>, clear: impl FnOnce(V) -> W) -> g::Operations<W> {
    g::Operations { load: load_op(ops.load, clear), store: store_op(ops.store) }
}

/// `None` for an external texture, which WebGL2 has nothing for.
pub(super) fn layout_entry(e: &r::BindGroupLayoutEntry) -> Option<g::BindGroupLayoutEntry> {
    let ty = match e.ty {
        r::BindingType::Buffer { ty, has_dynamic_offset, min_binding_size } => g::BindingType::Buffer {
            ty: match ty {
                r::BufferBindingType::Uniform => g::BufferBindingType::Uniform,
                r::BufferBindingType::Storage { read_only } => g::BufferBindingType::Storage { read_only },
            },
            has_dynamic_offset,
            min_binding_size,
        },
        r::BindingType::Sampler(ty) => g::BindingType::Sampler(sampler_type(ty)),
        r::BindingType::Texture { sample_type, view_dimension: view, multisampled } => g::BindingType::Texture {
            sample_type: match sample_type {
                r::TextureSampleType::Float { filterable } => g::TextureSampleType::Float { filterable },
                r::TextureSampleType::Depth => g::TextureSampleType::Depth,
                r::TextureSampleType::Sint => g::TextureSampleType::Sint,
                r::TextureSampleType::Uint => g::TextureSampleType::Uint,
            },
            view_dimension: view_dimension(view),
            multisampled,
        },
        r::BindingType::StorageTexture { access, format: f, view_dimension: view } => g::BindingType::StorageTexture {
            access: storage_access(access),
            format: format(f),
            view_dimension: view_dimension(view),
        },
        r::BindingType::ExternalTexture => return None,
    };
    Some(g::BindGroupLayoutEntry { binding: e.binding, visibility: stages(e.visibility), ty, count: e.count })
}

fn blend_component(c: r::BlendComponent) -> g::BlendComponent {
    g::BlendComponent {
        src_factor: blend_factor(c.src_factor),
        dst_factor: blend_factor(c.dst_factor),
        operation: blend_operation(c.operation),
    }
}

pub(super) fn color_target(t: &r::ColorTargetState) -> g::ColorTargetState {
    g::ColorTargetState {
        format: format(t.format),
        blend: t.blend.map(|b| g::BlendState { color: blend_component(b.color), alpha: blend_component(b.alpha) }),
        write_mask: color_writes(t.write_mask),
    }
}

pub(super) fn primitive(p: r::PrimitiveState) -> g::PrimitiveState {
    g::PrimitiveState {
        topology: topology(p.topology),
        strip_index_format: p.strip_index_format.map(index_format),
        front_face: front_face(p.front_face),
        cull_mode: p.cull_mode.map(face),
        unclipped_depth: p.unclipped_depth,
        polygon_mode: polygon_mode(p.polygon_mode),
        conservative: p.conservative,
    }
}

fn stencil_face(f: r::StencilFaceState) -> g::StencilFaceState {
    g::StencilFaceState {
        compare: compare(f.compare),
        fail_op: stencil_operation(f.fail_op),
        depth_fail_op: stencil_operation(f.depth_fail_op),
        pass_op: stencil_operation(f.pass_op),
    }
}

pub(super) fn depth_stencil(d: &r::DepthStencilState) -> g::DepthStencilState {
    g::DepthStencilState {
        format: format(d.format),
        depth_write_enabled: d.depth_write_enabled,
        depth_compare: d.depth_compare.map(compare),
        stencil: g::StencilState {
            front: stencil_face(d.stencil.front),
            back: stencil_face(d.stencil.back),
            read_mask: d.stencil.read_mask,
            write_mask: d.stencil.write_mask,
        },
        bias: g::DepthBiasState {
            constant: d.bias.constant,
            slope_scale: d.bias.slope_scale,
            clamp: d.bias.clamp,
        },
    }
}

pub(super) const fn multisample(m: r::MultisampleState) -> g::MultisampleState {
    g::MultisampleState { count: m.count, mask: m.mask, alpha_to_coverage_enabled: m.alpha_to_coverage_enabled }
}

pub(super) fn compilation_options<'a>(o: &r::PipelineCompilationOptions<'a>) -> g::PipelineCompilationOptions<'a> {
    g::PipelineCompilationOptions {
        constants: o.constants,
        zero_initialize_workgroup_memory: o.zero_initialize_workgroup_memory,
    }
}

pub(super) fn error(e: g::Error) -> r::Error {
    match e {
        g::Error::OutOfMemory { source } => r::Error::OutOfMemory { source: source.to_string().into() },
        g::Error::Validation { source, description } => r::Error::Validation { source: source.to_string().into(), description },
        g::Error::Internal { source, description } => r::Error::Internal { source: source.to_string().into(), description },
    }
}

pub(super) fn adapter_info(i: g::AdapterInfo) -> r::AdapterInfo {
    let ty = match i.device_type {
        g::DeviceType::Other => r::DeviceType::Other,
        g::DeviceType::IntegratedGpu => r::DeviceType::IntegratedGpu,
        g::DeviceType::DiscreteGpu => r::DeviceType::DiscreteGpu,
        g::DeviceType::VirtualGpu => r::DeviceType::VirtualGpu,
        g::DeviceType::Cpu => r::DeviceType::Cpu,
    };
    let mut info = r::AdapterInfo::new(ty, r::Backend::Gl);
    info.name = i.name;
    info.vendor = i.vendor;
    info.device = i.device;
    info.driver = i.driver;
    info.driver_info = i.driver_info;
    info
}
