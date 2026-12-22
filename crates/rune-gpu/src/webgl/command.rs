//! Command encoders and passes.

use core::cell::RefCell;
use core::fmt;
use core::hash::{Hash, Hasher};
use core::num::{NonZeroU32, NonZeroU64};
use core::ops::{Range, RangeBounds};
use std::sync::Arc;

use crate::bundle::PassContext;
use crate::error_hub::ErrorHub;
use crate::types::{
    BufferAddress, BufferAsyncError, BufferTransition, Color, CommandEncoderDescriptor, DeviceKey,
    DynamicOffset, Extent3d, IndexFormat, Label, MapMode, Operations, TexelCopyBufferInfo,
    TexelCopyTextureInfo, TextureTransition,
};

use super::convert;
use super::device::Device;
use super::pipeline::{BindGroup, ComputePipeline, RenderPipeline};
use super::resources::{Buffer, BufferSlice, QuerySet, Texture, TextureView, copy_texture};

pub(super) struct PendingMap {
    pub(super) buffer: Buffer,
    pub(super) mode: MapMode,
    pub(super) offset: BufferAddress,
    pub(super) size: BufferAddress,
    pub(super) callback: Box<dyn FnOnce(Result<(), BufferAsyncError>) + 'static>,
}
pub(super) type WorkDone = Box<dyn FnOnce() + 'static>;

#[derive(Clone, Debug)]
pub struct RenderPassColorAttachment<'tex> {
    pub view: &'tex TextureView,
    pub depth_slice: Option<u32>,
    pub resolve_target: Option<&'tex TextureView>,
    pub ops: Operations<Color>,
}

#[derive(Clone, Debug)]
pub struct RenderPassDepthStencilAttachment<'tex> {
    pub view: &'tex TextureView,
    pub depth_ops: Option<Operations<f32>>,
    pub stencil_ops: Option<Operations<u32>>,
}

#[derive(Clone, Debug)]
pub struct RenderPassTimestampWrites<'a> {
    pub query_set: &'a QuerySet,
    pub beginning_of_pass_write_index: Option<u32>,
    pub end_of_pass_write_index: Option<u32>,
}

#[derive(Clone, Debug, Default)]
pub struct RenderPassDescriptor<'a> {
    pub label: Label<'a>,
    pub color_attachments: &'a [Option<RenderPassColorAttachment<'a>>],
    pub depth_stencil_attachment: Option<RenderPassDepthStencilAttachment<'a>>,
    pub timestamp_writes: Option<RenderPassTimestampWrites<'a>>,
    pub occlusion_query_set: Option<&'a QuerySet>,
    pub multiview_mask: Option<NonZeroU32>,
}

#[derive(Clone, Debug)]
pub struct ComputePassTimestampWrites<'a> {
    pub query_set: &'a QuerySet,
    pub beginning_of_pass_write_index: Option<u32>,
    pub end_of_pass_write_index: Option<u32>,
}

#[derive(Clone, Debug, Default)]
pub struct ComputePassDescriptor<'a> {
    pub label: Label<'a>,
    pub timestamp_writes: Option<ComputePassTimestampWrites<'a>>,
}

/// What a command buffer asks for once it is submitted. Never submitted, its maps fail and its
/// completion callbacks go uncalled.
#[derive(Default)]
struct AfterSubmit {
    maps: Vec<PendingMap>,
    done: Vec<WorkDone>,
}

impl Drop for AfterSubmit {
    fn drop(&mut self) {
        for map in self.maps.drain(..) {
            (map.callback)(Err(BufferAsyncError));
        }
    }
}

pub struct CommandBuffer {
    raw: wgpu::CommandBuffer,
    after: AfterSubmit,
}

impl fmt::Debug for CommandBuffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CommandBuffer").finish_non_exhaustive()
    }
}

impl CommandBuffer {
    pub(super) fn take_for_submit(self) -> (wgpu::CommandBuffer, Vec<PendingMap>, Vec<WorkDone>) {
        let Self { raw, mut after } = self;
        (raw, core::mem::take(&mut after.maps), core::mem::take(&mut after.done))
    }
}

pub struct CommandEncoder {
    id: NonZeroU64,
    device_key: DeviceKey,
    raw: wgpu::CommandEncoder,
    error_hub: Arc<ErrorHub>,
    after: RefCell<AfterSubmit>,
}

impl fmt::Debug for CommandEncoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CommandEncoder").field("id", &self.id).finish()
    }
}
impl PartialEq for CommandEncoder {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}
impl Eq for CommandEncoder {}
impl Hash for CommandEncoder {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

impl CommandEncoder {
    /// The recorded commands hold the buffer already (see [`Buffer::destroy`]).
    pub fn defer_destroy_buffer(&self, buffer: Buffer) {
        drop(buffer);
    }

    #[must_use]
    pub fn begin_render_pass<'a>(&'a mut self, desc: &RenderPassDescriptor<'_>) -> RenderPass<'a> {
        let context = PassContext::from_attachments(
            desc.color_attachments.len(),
            desc.color_attachments
                .iter()
                .map(|a| a.as_ref().map(|c| (c.view.format(), c.view.texture().sample_count()))),
            desc.depth_stencil_attachment.as_ref().map(|d| {
                let samples = d.view.texture().sample_count();
                (d.view.format(), samples, d.depth_ops.is_some(), d.stencil_ops.is_some())
            }),
            desc.multiview_mask,
        );
        let color_attachments: Vec<_> = desc
            .color_attachments
            .iter()
            .map(|attachment| {
                attachment.as_ref().map(|a| wgpu::RenderPassColorAttachment {
                    view: a.view.raw(),
                    depth_slice: a.depth_slice,
                    resolve_target: a.resolve_target.map(TextureView::raw),
                    ops: convert::operations(a.ops, convert::color),
                })
            })
            .collect();
        let raw = self.raw.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: desc.label,
            color_attachments: &color_attachments,
            depth_stencil_attachment: desc.depth_stencil_attachment.as_ref().map(|d| {
                wgpu::RenderPassDepthStencilAttachment {
                    view: d.view.raw(),
                    depth_ops: d.depth_ops.map(|ops| convert::operations(ops, |v| v)),
                    stencil_ops: d.stencil_ops.map(|ops| convert::operations(ops, |v| v)),
                }
            }),
            timestamp_writes: desc.timestamp_writes.as_ref().map(|t| {
                wgpu::RenderPassTimestampWrites {
                    query_set: t.query_set.raw(),
                    beginning_of_pass_write_index: t.beginning_of_pass_write_index,
                    end_of_pass_write_index: t.end_of_pass_write_index,
                }
            }),
            occlusion_query_set: desc.occlusion_query_set.map(QuerySet::raw),
            multiview_mask: desc.multiview_mask,
        });
        RenderPass {
            raw,
            error_hub: Arc::clone(&self.error_hub),
            bundle_target: (self.device_key, context),
            has_pipeline: false,
            has_index_buffer: false,
            bound_bind_groups: 0,
            bound_vertex_buffers: 0,
        }
    }

    #[must_use]
    pub fn begin_compute_pass<'a>(&'a mut self, desc: &ComputePassDescriptor<'_>) -> ComputePass<'a> {
        let raw = self.raw.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: desc.label,
            timestamp_writes: desc.timestamp_writes.as_ref().map(|t| {
                wgpu::ComputePassTimestampWrites {
                    query_set: t.query_set.raw(),
                    beginning_of_pass_write_index: t.beginning_of_pass_write_index,
                    end_of_pass_write_index: t.end_of_pass_write_index,
                }
            }),
        });
        ComputePass { raw }
    }

    pub fn copy_buffer_to_buffer(
        &mut self,
        source: &Buffer,
        source_offset: BufferAddress,
        destination: &Buffer,
        destination_offset: BufferAddress,
        copy_size: impl Into<Option<BufferAddress>>,
    ) {
        self.raw.copy_buffer_to_buffer(
            source.raw(),
            source_offset,
            destination.raw(),
            destination_offset,
            copy_size,
        );
    }

    pub fn copy_buffer_to_texture(
        &mut self,
        source: TexelCopyBufferInfo<&Buffer>,
        destination: TexelCopyTextureInfo<&Texture>,
        copy_size: Extent3d,
    ) {
        self.raw.copy_buffer_to_texture(
            wgpu::TexelCopyBufferInfo {
                buffer: source.buffer.raw(),
                layout: convert::copy_layout(source.layout),
            },
            copy_texture(&destination),
            convert::extent(copy_size),
        );
    }

    pub fn copy_texture_to_buffer(
        &mut self,
        source: TexelCopyTextureInfo<&Texture>,
        destination: TexelCopyBufferInfo<&Buffer>,
        copy_size: Extent3d,
    ) {
        self.raw.copy_texture_to_buffer(
            copy_texture(&source),
            wgpu::TexelCopyBufferInfo {
                buffer: destination.buffer.raw(),
                layout: convert::copy_layout(destination.layout),
            },
            convert::extent(copy_size),
        );
    }

    pub fn copy_texture_to_texture(
        &mut self,
        source: TexelCopyTextureInfo<&Texture>,
        destination: TexelCopyTextureInfo<&Texture>,
        copy_size: Extent3d,
    ) {
        self.raw.copy_texture_to_texture(
            copy_texture(&source),
            copy_texture(&destination),
            convert::extent(copy_size),
        );
    }

    pub fn clear_buffer(&mut self, buffer: &Buffer, offset: BufferAddress, size: Option<BufferAddress>) {
        self.raw.clear_buffer(buffer.raw(), offset, size);
    }

    /// WebGL2 has no barriers.
    pub fn transition_resources<'a>(
        &mut self,
        _buffer_transitions: impl Iterator<Item = BufferTransition<&'a Buffer>>,
        _texture_transitions: impl Iterator<Item = TextureTransition<&'a Texture>>,
    ) {
    }

    pub fn resolve_query_set(
        &mut self,
        query_set: &QuerySet,
        query_range: Range<u32>,
        destination: &Buffer,
        destination_offset: BufferAddress,
    ) {
        self.raw.resolve_query_set(query_set.raw(), query_range, destination.raw(), destination_offset);
    }

    pub fn push_debug_group(&mut self, label: &str) {
        self.raw.push_debug_group(label);
    }
    pub fn pop_debug_group(&mut self) {
        self.raw.pop_debug_group();
    }
    pub fn insert_debug_marker(&mut self, label: &str) {
        self.raw.insert_debug_marker(label);
    }

    pub fn map_buffer_on_submit(
        &self,
        buffer: &Buffer,
        mode: MapMode,
        bounds: impl RangeBounds<BufferAddress>,
        callback: impl FnOnce(Result<(), BufferAsyncError>) + 'static,
    ) {
        let slice = buffer.slice(bounds);
        self.after.borrow_mut().maps.push(PendingMap {
            buffer: buffer.clone(),
            mode,
            offset: slice.offset(),
            size: slice.byte_len(),
            callback: Box::new(callback),
        });
    }

    pub fn on_submitted_work_done(&self, callback: impl FnOnce() + 'static) {
        self.after.borrow_mut().done.push(Box::new(callback));
    }

    #[must_use]
    pub fn finish(self) -> CommandBuffer {
        CommandBuffer { raw: self.raw.finish(), after: self.after.into_inner() }
    }
}

/// One render pass, ended when dropped.
pub struct RenderPass<'a> {
    raw: wgpu::RenderPass<'a>,
    error_hub: Arc<ErrorHub>,
    bundle_target: (DeviceKey, PassContext),
    has_pipeline: bool,
    has_index_buffer: bool,
    bound_bind_groups: u32,
    bound_vertex_buffers: u32,
}

impl fmt::Debug for RenderPass<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RenderPass").finish_non_exhaustive()
    }
}

/// The set bits of `slots`, lowest first.
fn each_slot(mut slots: u32) -> impl Iterator<Item = u32> {
    core::iter::from_fn(move || {
        let slot = (slots != 0).then(|| slots.trailing_zeros())?;
        slots &= slots - 1;
        Some(slot)
    })
}

impl RenderPass<'_> {
    /// As the browser's WebGPU does, a draw that could not be right is reported and left out;
    /// `wgpu` would fail the whole command buffer.
    fn check_draw(&self, call_name: &str, indexed: bool) -> bool {
        if !self.has_pipeline {
            self.report_bundle_error(format!("{call_name}: no render pipeline bound"));
            return false;
        }
        if indexed && !self.has_index_buffer {
            self.report_bundle_error(format!("{call_name}: no index buffer bound"));
            return false;
        }
        true
    }

    #[allow(clippy::unnecessary_wraps)] // the other backends' passes can be spent
    pub(crate) fn bundle_target(&self) -> Option<(DeviceKey, PassContext)> {
        Some(self.bundle_target)
    }

    pub(crate) fn reset_bundle_state(&mut self) {
        self.has_pipeline = false;
        self.has_index_buffer = false;
        for index in each_slot(core::mem::take(&mut self.bound_bind_groups)) {
            self.raw.set_bind_group(index, None, &[]);
        }
        for slot in each_slot(core::mem::take(&mut self.bound_vertex_buffers)) {
            self.raw.set_vertex_buffer(slot, None);
        }
    }

    pub(crate) fn report_bundle_error(&self, msg: String) {
        self.error_hub.report_validation(msg);
    }

    #[must_use]
    pub fn forget_lifetime(self) -> RenderPass<'static> {
        RenderPass {
            raw: self.raw.forget_lifetime(),
            error_hub: self.error_hub,
            bundle_target: self.bundle_target,
            has_pipeline: self.has_pipeline,
            has_index_buffer: self.has_index_buffer,
            bound_bind_groups: self.bound_bind_groups,
            bound_vertex_buffers: self.bound_vertex_buffers,
        }
    }

    pub fn set_pipeline(&mut self, pipeline: &RenderPipeline) {
        self.has_pipeline = true;
        self.raw.set_pipeline(pipeline.raw());
    }

    pub fn set_bind_group<'b>(
        &mut self,
        index: u32,
        bind_group: impl Into<Option<&'b BindGroup>>,
        offsets: &[DynamicOffset],
    ) {
        let group: Option<&BindGroup> = bind_group.into();
        let bit = 1u32.checked_shl(index).unwrap_or(0);
        if group.is_some() {
            self.bound_bind_groups |= bit;
        } else {
            self.bound_bind_groups &= !bit;
        }
        self.raw.set_bind_group(index, group.map(BindGroup::raw), offsets);
    }

    pub fn set_vertex_buffer(&mut self, slot: u32, buffer_slice: BufferSlice<'_>) {
        self.bound_vertex_buffers |= 1u32.checked_shl(slot).unwrap_or(0);
        self.raw.set_vertex_buffer(slot, buffer_slice.raw());
    }

    pub fn set_index_buffer(&mut self, buffer_slice: BufferSlice<'_>, index_format: IndexFormat) {
        self.has_index_buffer = true;
        self.raw.set_index_buffer(buffer_slice.raw(), convert::index_format(index_format));
    }

    pub fn draw(&mut self, vertices: Range<u32>, instances: Range<u32>) {
        if self.check_draw("RenderPass::draw", false) {
            self.raw.draw(vertices, instances);
        }
    }

    pub fn draw_indexed(&mut self, indices: Range<u32>, base_vertex: i32, instances: Range<u32>) {
        if self.check_draw("RenderPass::draw_indexed", true) {
            self.raw.draw_indexed(indices, base_vertex, instances);
        }
    }

    pub fn draw_indirect(&mut self, indirect_buffer: &Buffer, indirect_offset: BufferAddress) {
        if self.check_draw("RenderPass::draw_indirect", false) {
            self.raw.draw_indirect(indirect_buffer.raw(), indirect_offset);
        }
    }

    pub fn draw_indexed_indirect(&mut self, indirect_buffer: &Buffer, indirect_offset: BufferAddress) {
        if self.check_draw("RenderPass::draw_indexed_indirect", true) {
            self.raw.draw_indexed_indirect(indirect_buffer.raw(), indirect_offset);
        }
    }

    pub fn set_immediates(&mut self, offset: u32, data: &[u8]) {
        self.raw.set_immediates(offset, data);
    }
    pub fn set_viewport(&mut self, x: f32, y: f32, w: f32, h: f32, min_depth: f32, max_depth: f32) {
        self.raw.set_viewport(x, y, w, h, min_depth, max_depth);
    }
    pub fn set_scissor_rect(&mut self, x: u32, y: u32, w: u32, h: u32) {
        self.raw.set_scissor_rect(x, y, w, h);
    }
    pub fn set_blend_constant(&mut self, color: Color) {
        self.raw.set_blend_constant(convert::color(color));
    }
    pub fn set_stencil_reference(&mut self, reference: u32) {
        self.raw.set_stencil_reference(reference);
    }
    pub fn begin_occlusion_query(&mut self, query_index: u32) {
        self.raw.begin_occlusion_query(query_index);
    }
    pub fn end_occlusion_query(&mut self) {
        self.raw.end_occlusion_query();
    }
    pub fn push_debug_group(&mut self, label: &str) {
        self.raw.push_debug_group(label);
    }
    pub fn pop_debug_group(&mut self) {
        self.raw.pop_debug_group();
    }
    pub fn insert_debug_marker(&mut self, label: &str) {
        self.raw.insert_debug_marker(label);
    }
}

/// One compute pass. WebGL2 has no compute shaders: making a pipeline for one already failed.
pub struct ComputePass<'a> {
    raw: wgpu::ComputePass<'a>,
}

impl fmt::Debug for ComputePass<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ComputePass").finish_non_exhaustive()
    }
}

impl ComputePass<'_> {
    #[must_use]
    pub fn forget_lifetime(self) -> ComputePass<'static> {
        ComputePass { raw: self.raw.forget_lifetime() }
    }
    pub fn set_pipeline(&mut self, pipeline: &ComputePipeline) {
        self.raw.set_pipeline(pipeline.raw());
    }
    pub fn set_bind_group<'b>(
        &mut self,
        index: u32,
        bind_group: impl Into<Option<&'b BindGroup>>,
        offsets: &[DynamicOffset],
    ) {
        self.raw.set_bind_group(index, bind_group.into().map(BindGroup::raw), offsets);
    }
    pub fn set_immediates(&mut self, offset: u32, data: &[u8]) {
        self.raw.set_immediates(offset, data);
    }
    pub fn dispatch_workgroups(&mut self, x: u32, y: u32, z: u32) {
        self.raw.dispatch_workgroups(x, y, z);
    }
    pub fn dispatch_workgroups_indirect(
        &mut self,
        indirect_buffer: &Buffer,
        indirect_offset: BufferAddress,
    ) {
        self.raw.dispatch_workgroups_indirect(indirect_buffer.raw(), indirect_offset);
    }
    pub fn push_debug_group(&mut self, label: &str) {
        self.raw.push_debug_group(label);
    }
    pub fn pop_debug_group(&mut self) {
        self.raw.pop_debug_group();
    }
    pub fn insert_debug_marker(&mut self, label: &str) {
        self.raw.insert_debug_marker(label);
    }
}

impl Device {
    #[must_use]
    pub fn create_command_encoder(
        &self,
        desc: &CommandEncoderDescriptor<Label<'_>>,
    ) -> CommandEncoder {
        CommandEncoder {
            id: DeviceKey::next().0,
            device_key: self.key(),
            raw: self
                .raw()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: desc.label }),
            error_hub: Arc::clone(&self.inner.error_hub),
            after: RefCell::default(),
        }
    }
}
