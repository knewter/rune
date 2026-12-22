//! Shader modules, layouts, bind groups and pipelines. `wgpu` translates the WGSL to GLSL ES.

use core::future::{Ready, ready};
use core::num::NonZeroU32;
use std::rc::Rc;

use crate::types::{
    BindGroupLayoutEntry, BufferAddress, BufferSize, ColorTargetState, CompilationInfo,
    CompilationMessage, CompilationMessageType, DepthStencilState, Error, ErrorFilter, Label,
    MultisampleState, PipelineCacheDescriptor, PipelineCompilationOptions, PrimitiveState,
    ShaderModuleDescriptor, ShaderSource, SourceLocation, VertexBufferLayout,
};

use super::convert;
use super::device::{Device, answered};
use super::resources::{Buffer, ExternalTexture, Sampler, TextureView};

/// The browser keeps its own program cache; a handle only for the native signature.
#[derive(Clone, Debug, Default)]
pub struct PipelineCache;

impl PipelineCache {
    #[must_use]
    pub fn get_data(&self) -> Option<Vec<u8>> {
        None
    }
}

macro_rules! handle {
    ($(#[$m:meta])* $name:ident($raw:ty)) => {
        $(#[$m])*
        #[derive(Clone, Debug)]
        pub struct $name {
            raw: Rc<$raw>,
        }
        impl PartialEq for $name {
            fn eq(&self, other: &Self) -> bool {
                Rc::ptr_eq(&self.raw, &other.raw)
            }
        }
        impl Eq for $name {}
        impl $name {
            pub(super) fn new(raw: $raw) -> Self {
                Self { raw: Rc::new(raw) }
            }
            #[inline]
            pub(super) fn raw(&self) -> &$raw {
                &self.raw
            }
        }
    };
}
pub(super) use handle;

handle!(ShaderModule(wgpu::ShaderModule));
handle!(BindGroupLayout(wgpu::BindGroupLayout));
handle!(BindGroup(wgpu::BindGroup));
handle!(PipelineLayout(wgpu::PipelineLayout));
handle!(RenderPipeline(wgpu::RenderPipeline));
handle!(ComputePipeline(wgpu::ComputePipeline));

impl ShaderModule {
    pub fn get_compilation_info(&self) -> Ready<CompilationInfo> {
        let info = answered(self.raw.get_compilation_info());
        let messages = info.messages.into_iter().map(|m| CompilationMessage {
            message: m.message,
            message_type: match m.message_type {
                wgpu::CompilationMessageType::Error => CompilationMessageType::Error,
                wgpu::CompilationMessageType::Warning => CompilationMessageType::Warning,
                wgpu::CompilationMessageType::Info => CompilationMessageType::Info,
            },
            location: m.location.map(|l| SourceLocation {
                line_number: l.line_number,
                line_position: l.line_position,
                offset: l.offset,
                length: l.length,
            }),
        });
        ready(CompilationInfo { messages: messages.collect() })
    }
}

impl RenderPipeline {
    #[must_use]
    pub fn get_bind_group_layout(&self, index: u32) -> BindGroupLayout {
        BindGroupLayout::new(self.raw.get_bind_group_layout(index))
    }
}

impl ComputePipeline {
    #[must_use]
    pub fn get_bind_group_layout(&self, index: u32) -> BindGroupLayout {
        BindGroupLayout::new(self.raw.get_bind_group_layout(index))
    }
}

#[derive(Clone, Debug)]
pub struct BindGroupLayoutDescriptor<'a> {
    pub label: Label<'a>,
    pub entries: &'a [BindGroupLayoutEntry],
}

#[derive(Clone, Debug)]
pub struct BufferBinding<'a> {
    pub buffer: &'a Buffer,
    pub offset: BufferAddress,
    pub size: Option<BufferSize>,
}

#[derive(Clone, Debug)]
pub enum BindingResource<'a> {
    Buffer(BufferBinding<'a>),
    Sampler(&'a Sampler),
    TextureView(&'a TextureView),
    ExternalTexture(&'a ExternalTexture),
}

#[derive(Clone, Debug)]
pub struct BindGroupEntry<'a> {
    pub binding: u32,
    pub resource: BindingResource<'a>,
}

#[derive(Clone, Debug)]
pub struct BindGroupDescriptor<'a> {
    pub label: Label<'a>,
    pub layout: &'a BindGroupLayout,
    pub entries: &'a [BindGroupEntry<'a>],
}

#[derive(Clone, Debug, Default)]
pub struct PipelineLayoutDescriptor<'a> {
    pub label: Label<'a>,
    pub bind_group_layouts: &'a [Option<&'a BindGroupLayout>],
    pub immediate_size: u32,
}

#[derive(Clone, Debug)]
pub struct VertexState<'a> {
    pub module: &'a ShaderModule,
    pub entry_point: Option<&'a str>,
    pub compilation_options: PipelineCompilationOptions<'a>,
    pub buffers: &'a [Option<VertexBufferLayout<'a>>],
}

#[derive(Clone, Debug)]
pub struct FragmentState<'a> {
    pub module: &'a ShaderModule,
    pub entry_point: Option<&'a str>,
    pub compilation_options: PipelineCompilationOptions<'a>,
    pub targets: &'a [Option<ColorTargetState>],
}

#[derive(Clone, Debug)]
pub struct RenderPipelineDescriptor<'a> {
    pub label: Label<'a>,
    pub layout: Option<&'a PipelineLayout>,
    pub vertex: VertexState<'a>,
    pub primitive: PrimitiveState,
    pub depth_stencil: Option<DepthStencilState>,
    pub multisample: MultisampleState,
    pub fragment: Option<FragmentState<'a>>,
    pub multiview_mask: Option<NonZeroU32>,
    pub cache: Option<&'a PipelineCache>,
}

#[derive(Clone, Debug)]
pub struct ComputePipelineDescriptor<'a> {
    pub label: Label<'a>,
    pub layout: Option<&'a PipelineLayout>,
    pub module: &'a ShaderModule,
    pub entry_point: Option<&'a str>,
    pub compilation_options: PipelineCompilationOptions<'a>,
    pub cache: Option<&'a PipelineCache>,
}

impl Device {
    #[must_use]
    pub fn create_shader_module(&self, desc: ShaderModuleDescriptor<'_>) -> ShaderModule {
        let source = match desc.source {
            ShaderSource::Wgsl(wgsl) => wgsl,
            ShaderSource::Dummy(_) => "".into(),
        };
        ShaderModule::new(self.raw().create_shader_module(wgpu::ShaderModuleDescriptor {
            label: desc.label,
            source: wgpu::ShaderSource::Wgsl(source),
        }))
    }

    #[must_use]
    pub fn create_bind_group_layout(&self, desc: &BindGroupLayoutDescriptor<'_>) -> BindGroupLayout {
        let entries: Vec<_> = desc.entries.iter().filter_map(convert::layout_entry).collect();
        if entries.len() != desc.entries.len() {
            self.inner.error_hub.report_validation(format!(
                "{}: WebGL2 has no external textures",
                desc.label.unwrap_or("bind group layout")
            ));
        }
        BindGroupLayout::new(self.raw().create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: desc.label,
            entries: &entries,
        }))
    }

    #[must_use]
    pub fn create_bind_group(&self, desc: &BindGroupDescriptor<'_>) -> BindGroup {
        let entries: Vec<_> = desc
            .entries
            .iter()
            .map(|entry| wgpu::BindGroupEntry {
                binding: entry.binding,
                resource: match &entry.resource {
                    BindingResource::Buffer(b) => wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: b.buffer.raw(),
                        offset: b.offset,
                        size: b.size,
                    }),
                    BindingResource::Sampler(s) => wgpu::BindingResource::Sampler(s.raw()),
                    BindingResource::TextureView(v) => wgpu::BindingResource::TextureView(v.raw()),
                    BindingResource::ExternalTexture(t) => match **t {},
                },
            })
            .collect();
        BindGroup::new(self.raw().create_bind_group(&wgpu::BindGroupDescriptor {
            label: desc.label,
            layout: desc.layout.raw(),
            entries: &entries,
        }))
    }

    #[must_use]
    pub fn create_pipeline_layout(&self, desc: &PipelineLayoutDescriptor<'_>) -> PipelineLayout {
        let layouts: Vec<_> =
            desc.bind_group_layouts.iter().map(|l| l.map(BindGroupLayout::raw)).collect();
        PipelineLayout::new(self.raw().create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: desc.label,
            bind_group_layouts: &layouts,
            immediate_size: desc.immediate_size,
        }))
    }

    #[must_use]
    pub fn create_render_pipeline(&self, desc: &RenderPipelineDescriptor<'_>) -> RenderPipeline {
        let attributes: Vec<Vec<wgpu::VertexAttribute>> = desc
            .vertex
            .buffers
            .iter()
            .map(|layout| {
                let attributes = layout.as_ref().map_or(&[][..], |l| l.attributes);
                attributes
                    .iter()
                    .map(|a| wgpu::VertexAttribute {
                        format: convert::vertex_format(a.format),
                        offset: a.offset,
                        shader_location: a.shader_location,
                    })
                    .collect()
            })
            .collect();
        let buffers: Vec<_> = desc
            .vertex
            .buffers
            .iter()
            .zip(&attributes)
            .map(|(layout, attributes)| {
                layout.as_ref().map(|l| wgpu::VertexBufferLayout {
                    array_stride: l.array_stride,
                    step_mode: convert::step_mode(l.step_mode),
                    attributes,
                })
            })
            .collect();
        let targets: Vec<_> = desc
            .fragment
            .iter()
            .flat_map(|f| f.targets)
            .map(|t| t.as_ref().map(convert::color_target))
            .collect();
        RenderPipeline::new(self.raw().create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: desc.label,
            layout: desc.layout.map(PipelineLayout::raw),
            vertex: wgpu::VertexState {
                module: desc.vertex.module.raw(),
                entry_point: desc.vertex.entry_point,
                compilation_options: convert::compilation_options(&desc.vertex.compilation_options),
                buffers: &buffers,
            },
            primitive: convert::primitive(desc.primitive),
            depth_stencil: desc.depth_stencil.as_ref().map(convert::depth_stencil),
            multisample: convert::multisample(desc.multisample),
            fragment: desc.fragment.as_ref().map(|f| wgpu::FragmentState {
                module: f.module.raw(),
                entry_point: f.entry_point,
                compilation_options: convert::compilation_options(&f.compilation_options),
                targets: &targets,
            }),
            multiview_mask: desc.multiview_mask,
            cache: None,
        }))
    }

    /// WebGL2 has no asynchronous form: this links now, unless the caller defers links
    /// ([`Device::set_defer_program_links`]).
    pub fn create_render_pipeline_async(
        &self,
        desc: &RenderPipelineDescriptor<'_>,
    ) -> Ready<Result<RenderPipeline, Error>> {
        ready(self.or_error(|| self.create_render_pipeline(desc)))
    }

    #[must_use]
    pub fn create_compute_pipeline(&self, desc: &ComputePipelineDescriptor<'_>) -> ComputePipeline {
        ComputePipeline::new(self.raw().create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: desc.label,
            layout: desc.layout.map(PipelineLayout::raw),
            module: desc.module.raw(),
            entry_point: desc.entry_point,
            compilation_options: convert::compilation_options(&desc.compilation_options),
            cache: None,
        }))
    }

    pub fn create_compute_pipeline_async(
        &self,
        desc: &ComputePipelineDescriptor<'_>,
    ) -> Ready<Result<ComputePipeline, Error>> {
        ready(self.or_error(|| self.create_compute_pipeline(desc)))
    }

    fn or_error<T>(&self, create: impl FnOnce() -> T) -> Result<T, Error> {
        let internal = self.push_error_scope(ErrorFilter::Internal);
        let validation = self.push_error_scope(ErrorFilter::Validation);
        let created = create();
        let validation = validation.pop().into_inner();
        let internal = internal.pop().into_inner();
        validation.or(internal).map_or(Ok(created), Err)
    }

    /// # Safety
    ///
    /// Nothing to uphold: the browser keeps its own cache and `_desc` is ignored.
    #[allow(unsafe_code)]
    #[must_use]
    pub unsafe fn create_pipeline_cache(&self, _desc: &PipelineCacheDescriptor<'_>) -> PipelineCache {
        PipelineCache
    }
}
