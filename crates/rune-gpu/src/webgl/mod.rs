//! WebGL2, for a browser that has a GPU and no WebGPU (the `webgl` feature, `wasm32` only).
//!
//! `wgpu` drives the context and translates the WGSL. This module gives it the names and shapes
//! the other backends have (compare [`crate::webgpu::exports`]) and converts at the edge, so
//! nothing outside this directory names a `wgpu` type. A module is built with this backend or with
//! the browser's own WebGPU, never both: the loader picks one before it downloads either
//! (`scripts/web-build.sh --dual-gpu`).

#[cfg(target_feature = "atomics")]
compile_error!("rune-gpu's `webgl` backend keeps its handles in `Rc` and needs wasm without threads");

pub mod command;
mod convert;
pub mod device;
#[path = "../webgpu/external.rs"]
pub mod external;
pub mod pipeline;
pub mod resources;
pub mod surface;

pub mod exports {
    pub use raw_window_handle as rwh;
    pub use web_sys;

    pub use crate::types::WriteOnly;

    pub type TextureDescriptor<'a> =
        crate::types::TextureDescriptor<crate::types::Label<'a>, &'a [crate::types::TextureFormat]>;
    pub type ExternalTextureDescriptor<'a> =
        crate::types::ExternalTextureDescriptor<crate::types::Label<'a>>;
    pub type CommandEncoderDescriptor<'a> =
        crate::types::CommandEncoderDescriptor<crate::types::Label<'a>>;

    pub use super::command::{
        CommandBuffer, CommandEncoder, ComputePass, ComputePassDescriptor,
        ComputePassTimestampWrites, RenderPass, RenderPassColorAttachment,
        RenderPassDepthStencilAttachment, RenderPassDescriptor, RenderPassTimestampWrites,
    };
    pub use super::device::{
        Adapter, DeferredLinks, Device, ErrorScopeGuard, Instance, UncapturedErrorHandler,
        raw_js_device,
    };
    pub use super::external::{CopyExternalImageSourceInfo, ExternalImageSource};
    pub use super::pipeline::{
        BindGroup, BindGroupDescriptor, BindGroupEntry, BindGroupLayout, BindGroupLayoutDescriptor,
        BindingResource, BufferBinding, ComputePipeline, ComputePipelineDescriptor, FragmentState,
        PipelineCache, PipelineLayout, PipelineLayoutDescriptor, RenderPipeline,
        RenderPipelineDescriptor, ShaderModule, VertexState,
    };
    pub use super::resources::{
        Buffer, BufferSlice, BufferView, BufferViewMut, ExternalTexture, QuerySet, Queue,
        QueueWriteBufferView, Sampler, Texture, TextureView,
    };
    pub use super::surface::{CurrentSurfaceTexture, Surface, SurfaceTexture};

    pub mod util {
        use super::{Buffer, Device};
        use crate::types::{BufferDescriptor, BufferUsages, COPY_BUFFER_ALIGNMENT, Label};

        #[derive(Clone, Debug)]
        pub struct BufferInitDescriptor<'a> {
            pub label: Label<'a>,
            pub contents: &'a [u8],
            pub usage: BufferUsages,
        }

        pub trait DeviceExt {
            fn create_buffer_init(&self, descriptor: &BufferInitDescriptor<'_>) -> Buffer;
        }

        impl DeviceExt for Device {
            fn create_buffer_init(&self, descriptor: &BufferInitDescriptor<'_>) -> Buffer {
                let buffer = self.create_buffer(&BufferDescriptor {
                    label: descriptor.label,
                    size: (descriptor.contents.len() as u64).next_multiple_of(COPY_BUFFER_ALIGNMENT),
                    usage: descriptor.usage,
                    mapped_at_creation: true,
                });
                if !descriptor.contents.is_empty() {
                    buffer
                        .write_mapped_at_creation(descriptor.contents)
                        .expect("mapped_at_creation buffer range must be mappable");
                }
                buffer.unmap();
                buffer
            }
        }
    }
}
