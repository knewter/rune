//! Buffers, textures, samplers, query sets and the queue that fills them.

use core::cell::Cell;
use core::fmt;
use core::ops::{Bound, Deref, DerefMut, RangeBounds};
use core::slice::SliceIndex;
use std::rc::Rc;

use wasm_bindgen::JsValue;

use crate::types::{
    BufferAddress, BufferAsyncError, BufferDescriptor, BufferSize, BufferUsages,
    CopyExternalImageDestInfo, Extent3d, ExternalTextureDescriptor, Label, MapMode, MapRangeError,
    Origin3d, PredefinedColorSpace, QuerySetDescriptor, SamplerDescriptor, SubmissionIndex,
    TexelCopyBufferLayout, TexelCopyTextureInfo, TextureAspect, TextureDescriptor,
    TextureDimension, TextureFormat, TextureUsages, TextureViewDescriptor, WriteOnly,
};

use super::command::CommandBuffer;
use super::convert;
use super::device::{Device, OneThread};
use super::external::{CopyExternalImageSourceInfo, ExternalImageSource};
use super::pipeline::{BindingResource, BufferBinding, handle};
use super::surface::SurfaceTexture;

struct BufferInner {
    raw: wgpu::Buffer,
    size: BufferAddress,
    usage: BufferUsages,
}

#[derive(Clone)]
pub struct Buffer {
    inner: Rc<BufferInner>,
}

impl fmt::Debug for Buffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Buffer")
            .field("size", &self.inner.size)
            .field("usage", &self.inner.usage)
            .finish()
    }
}
impl PartialEq for Buffer {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.inner, &other.inner)
    }
}
impl Eq for Buffer {}
impl core::hash::Hash for Buffer {
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) {
        Rc::as_ptr(&self.inner).hash(state);
    }
}

impl Buffer {
    #[inline]
    pub(super) fn raw(&self) -> &wgpu::Buffer {
        &self.inner.raw
    }
    #[inline]
    #[must_use]
    pub fn size(&self) -> BufferAddress {
        self.inner.size
    }
    #[inline]
    #[must_use]
    pub fn usage(&self) -> BufferUsages {
        self.inner.usage
    }
    #[inline]
    #[must_use]
    pub fn as_entire_buffer_binding(&self) -> BufferBinding<'_> {
        BufferBinding { buffer: self, offset: 0, size: None }
    }
    #[inline]
    #[must_use]
    pub fn as_entire_binding(&self) -> BindingResource<'_> {
        BindingResource::Buffer(self.as_entire_buffer_binding())
    }

    /// The part of `bounds` that lies inside the buffer.
    #[must_use]
    pub fn slice<S: RangeBounds<BufferAddress>>(&self, bounds: S) -> BufferSlice<'_> {
        let (offset, size) = clamp_buffer_range(bounds, self.inner.size);
        BufferSlice { buffer: self, offset, size }
    }

    pub fn map_async(
        &self,
        mode: MapMode,
        bounds: impl RangeBounds<BufferAddress>,
        callback: impl FnOnce(Result<(), BufferAsyncError>) + 'static,
    ) {
        self.slice(bounds).map_async(mode, callback);
    }

    pub fn get_mapped_range<S: RangeBounds<BufferAddress>>(
        &self,
        bounds: S,
    ) -> Result<BufferView, MapRangeError> {
        self.slice(bounds).get_mapped_range()
    }

    pub fn get_mapped_range_mut<S: RangeBounds<BufferAddress>>(
        &self,
        bounds: S,
    ) -> Result<BufferViewMut, MapRangeError> {
        self.slice(bounds).get_mapped_range_mut()
    }

    pub(super) fn write_mapped_at_creation(&self, contents: &[u8]) -> Result<(), MapRangeError> {
        self.get_mapped_range_mut(..contents.len() as BufferAddress)?.copy_from_slice(contents);
        Ok(())
    }

    pub fn unmap(&self) {
        self.inner.raw.unmap();
    }

    /// Nothing now: a pass still being recorded, or submitted and not yet run, may read it, and
    /// `wgpu` frees the buffer when the last of those and the last handle are gone.
    pub fn destroy(&self) {}
}

fn clamp_buffer_range(
    bounds: impl RangeBounds<BufferAddress>,
    len: BufferAddress,
) -> (BufferAddress, BufferAddress) {
    let start = match bounds.start_bound() {
        Bound::Included(&b) => b,
        Bound::Excluded(&b) => b.saturating_add(1),
        Bound::Unbounded => 0,
    };
    let end = match bounds.end_bound() {
        Bound::Included(&b) => b.saturating_add(1),
        Bound::Excluded(&b) => b,
        Bound::Unbounded => len,
    };
    let start = start.min(len);
    (start, end.clamp(start, len) - start)
}

#[derive(Clone, Copy, Debug)]
pub struct BufferSlice<'a> {
    buffer: &'a Buffer,
    offset: BufferAddress,
    size: BufferAddress,
}

impl<'a> BufferSlice<'a> {
    #[inline]
    #[must_use]
    pub fn buffer(&self) -> &'a Buffer {
        self.buffer
    }
    #[inline]
    #[must_use]
    pub fn offset(&self) -> BufferAddress {
        self.offset
    }
    #[inline]
    #[must_use]
    pub fn size(&self) -> BufferSize {
        BufferSize::new(self.size).expect("BufferSlice size must be non-zero")
    }
    #[inline]
    #[must_use]
    pub fn byte_len(&self) -> BufferAddress {
        self.size
    }

    #[inline]
    pub(super) fn raw(&self) -> wgpu::BufferSlice<'a> {
        self.buffer.raw().slice(self.offset..self.offset + self.size)
    }

    pub fn map_async(
        &self,
        mode: MapMode,
        callback: impl FnOnce(Result<(), BufferAsyncError>) + 'static,
    ) {
        self.raw().map_async(convert::map_mode(mode), move |mapped| {
            callback(mapped.map_err(|_| BufferAsyncError));
        });
    }

    pub fn get_mapped_range(&self) -> Result<BufferView, MapRangeError> {
        match self.raw().get_mapped_range() {
            Ok(raw) => Ok(BufferView { raw }),
            Err(err) => Err(MapRangeError(err.to_string())),
        }
    }

    pub fn get_mapped_range_mut(&self) -> Result<BufferViewMut, MapRangeError> {
        match self.raw().get_mapped_range_mut() {
            Ok(raw) => Ok(BufferViewMut { raw }),
            Err(err) => Err(MapRangeError(err.to_string())),
        }
    }
}

#[derive(Debug)]
pub struct BufferView {
    raw: wgpu::BufferView,
}
impl Deref for BufferView {
    type Target = [u8];
    #[inline]
    fn deref(&self) -> &[u8] {
        &self.raw
    }
}

#[derive(Debug)]
pub struct BufferViewMut {
    raw: wgpu::BufferViewMut,
}

impl BufferViewMut {
    /// `wgpu` lends mapped memory for writing only, because a native driver's may be uncached or
    /// uninitialised. WebGL2 maps nothing: `wgpu-hal` keeps the bytes in an ordinary vector and
    /// uploads them on unmap, so they can be read back too.
    #[inline]
    #[allow(unsafe_code)]
    fn bytes(&mut self) -> &mut [u8] {
        let mut bytes = self.raw.slice(..);
        // SAFETY: the pointer covers this view's range of `wgpu-hal`'s own initialised `Vec<u8>`
        // (`gles::BufferBacking::Host` or the copy `map_buffer` fills), which lives while the
        // buffer is mapped; `wgpu` refuses an overlapping view, and `self` is borrowed for as long
        // as the slice is.
        unsafe { bytes.as_raw_ptr().as_mut() }
    }

    #[must_use]
    pub fn slice<I: SliceIndex<[u8], Output = [u8]>>(&mut self, bounds: I) -> WriteOnly<'_, [u8]> {
        WriteOnly::new(&mut self.bytes()[bounds])
    }

    #[inline]
    pub fn copy_from_slice(&mut self, src: &[u8]) {
        self.raw.copy_from_slice(src);
    }
}

impl Deref for BufferViewMut {
    type Target = [u8];
    #[inline]
    #[allow(unsafe_code)]
    fn deref(&self) -> &[u8] {
        // SAFETY: only the pointer is taken through `&mut`; the bytes are then read, under the
        // shared borrow of `self`, from the memory `bytes` describes.
        unsafe {
            let raw = core::ptr::from_ref(&self.raw).cast_mut();
            (*raw).slice(..).as_raw_ptr().as_ref()
        }
    }
}
impl DerefMut for BufferViewMut {
    #[inline]
    fn deref_mut(&mut self) -> &mut [u8] {
        self.bytes()
    }
}

struct TextureInner {
    raw: wgpu::Texture,
    size: Extent3d,
    mip_level_count: u32,
    sample_count: u32,
    dimension: TextureDimension,
    format: TextureFormat,
    usage: TextureUsages,
}

#[derive(Clone)]
pub struct Texture {
    inner: Rc<TextureInner>,
}

impl fmt::Debug for Texture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Texture")
            .field("size", &self.inner.size)
            .field("format", &self.inner.format)
            .field("mip_level_count", &self.inner.mip_level_count)
            .finish()
    }
}
impl PartialEq for Texture {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.inner, &other.inner)
    }
}
impl Eq for Texture {}
impl core::hash::Hash for Texture {
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) {
        Rc::as_ptr(&self.inner).hash(state);
    }
}

impl Texture {
    /// The canvas's texture for one frame.
    pub(super) fn of_surface(raw: wgpu::Texture) -> Self {
        let size = raw.size();
        Self {
            inner: Rc::new(TextureInner {
                size: Extent3d {
                    width: size.width,
                    height: size.height,
                    depth_or_array_layers: size.depth_or_array_layers,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: TextureDimension::D2,
                format: convert::from_format(raw.format()),
                usage: convert::from_texture_usages(raw.usage()),
                raw,
            }),
        }
    }

    #[inline]
    pub(super) fn raw(&self) -> &wgpu::Texture {
        &self.inner.raw
    }

    #[must_use]
    pub fn create_view(&self, desc: &TextureViewDescriptor<Label<'_>>) -> TextureView {
        let raw = self.inner.raw.create_view(&wgpu::TextureViewDescriptor {
            label: desc.label,
            format: desc.format.map(convert::format),
            dimension: desc.dimension.map(convert::view_dimension),
            usage: desc.usage.map(convert::texture_usages),
            aspect: convert::aspect(desc.aspect),
            base_mip_level: desc.base_mip_level,
            mip_level_count: desc.mip_level_count,
            base_array_layer: desc.base_array_layer,
            array_layer_count: desc.array_layer_count,
        });
        TextureView {
            raw: Rc::new(raw),
            texture: self.clone(),
            format: desc.format.unwrap_or(self.inner.format),
        }
    }

    #[inline]
    pub fn destroy(&self) {
        self.inner.raw.destroy();
    }
    #[inline]
    #[must_use]
    pub fn size(&self) -> Extent3d {
        self.inner.size
    }
    #[inline]
    #[must_use]
    pub fn width(&self) -> u32 {
        self.inner.size.width
    }
    #[inline]
    #[must_use]
    pub fn height(&self) -> u32 {
        self.inner.size.height
    }
    #[inline]
    #[must_use]
    pub fn depth_or_array_layers(&self) -> u32 {
        self.inner.size.depth_or_array_layers
    }
    #[inline]
    #[must_use]
    pub fn mip_level_count(&self) -> u32 {
        self.inner.mip_level_count
    }
    #[inline]
    #[must_use]
    pub fn sample_count(&self) -> u32 {
        self.inner.sample_count
    }
    #[inline]
    #[must_use]
    pub fn dimension(&self) -> TextureDimension {
        self.inner.dimension
    }
    #[inline]
    #[must_use]
    pub fn format(&self) -> TextureFormat {
        self.inner.format
    }
    #[inline]
    #[must_use]
    pub fn usage(&self) -> TextureUsages {
        self.inner.usage
    }
    #[must_use]
    pub fn as_image_copy(&self) -> TexelCopyTextureInfo<&Self> {
        TexelCopyTextureInfo {
            texture: self,
            mip_level: 0,
            origin: Origin3d::ZERO,
            aspect: TextureAspect::All,
        }
    }
}

pub(super) fn copy_texture<'a>(
    info: &TexelCopyTextureInfo<&'a Texture>,
) -> wgpu::TexelCopyTextureInfo<'a> {
    wgpu::TexelCopyTextureInfo {
        texture: info.texture.raw(),
        mip_level: info.mip_level,
        origin: convert::origin(info.origin),
        aspect: convert::aspect(info.aspect),
    }
}

#[derive(Clone, Debug)]
pub struct TextureView {
    raw: Rc<wgpu::TextureView>,
    texture: Texture,
    format: TextureFormat,
}
impl PartialEq for TextureView {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.raw, &other.raw)
    }
}
impl Eq for TextureView {}
impl TextureView {
    #[inline]
    pub(super) fn raw(&self) -> &wgpu::TextureView {
        &self.raw
    }
    #[inline]
    pub(crate) fn format(&self) -> TextureFormat {
        self.format
    }
    #[inline]
    #[must_use]
    pub fn texture(&self) -> &Texture {
        &self.texture
    }
}

handle!(Sampler(wgpu::Sampler));
handle!(QuerySet(wgpu::QuerySet));
impl QuerySet {
    /// Freed with its last handle.
    pub fn destroy(&self) {}
}

/// WebGL2 has none, so there is never one of these.
#[derive(Clone, Copy, Debug)]
pub enum ExternalTexture {}
impl ExternalTexture {
    pub fn destroy(&self) {
        match *self {}
    }
}

/// Bytes to fill, written to the buffer when dropped ([`Queue::write_buffer_with`]).
pub struct QueueWriteBufferView<'a> {
    queue: &'a Queue,
    buffer: Buffer,
    offset: BufferAddress,
    data: Vec<u8>,
}
impl Deref for QueueWriteBufferView<'_> {
    type Target = [u8];
    #[inline]
    fn deref(&self) -> &[u8] {
        &self.data
    }
}
impl DerefMut for QueueWriteBufferView<'_> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.data
    }
}
impl Drop for QueueWriteBufferView<'_> {
    fn drop(&mut self) {
        self.queue.write_buffer(&self.buffer, self.offset, &self.data);
    }
}

struct QueueInner {
    raw: wgpu::Queue,
    next_submission: Cell<u64>,
}

#[derive(Clone)]
pub struct Queue {
    inner: Rc<QueueInner>,
}

impl fmt::Debug for Queue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Queue").field("next_submission", &self.inner.next_submission.get()).finish()
    }
}

impl Queue {
    pub(super) fn new(raw: wgpu::Queue) -> Self {
        Self { inner: Rc::new(QueueInner { raw, next_submission: Cell::new(1) }) }
    }

    #[inline]
    pub(super) fn raw(&self) -> &wgpu::Queue {
        &self.inner.raw
    }

    pub fn write_buffer(&self, buffer: &Buffer, offset: BufferAddress, data: &[u8]) {
        if !data.is_empty() {
            self.inner.raw.write_buffer(buffer.raw(), offset, data);
        }
    }

    #[must_use]
    pub fn write_buffer_with(
        &self,
        buffer: &Buffer,
        offset: BufferAddress,
        size: BufferSize,
    ) -> Option<QueueWriteBufferView<'_>> {
        let len = usize::try_from(size.get()).ok()?;
        Some(QueueWriteBufferView { queue: self, buffer: buffer.clone(), offset, data: vec![0; len] })
    }

    pub fn write_texture(
        &self,
        texture: TexelCopyTextureInfo<&Texture>,
        data: &[u8],
        data_layout: TexelCopyBufferLayout,
        size: Extent3d,
    ) {
        self.inner.raw.write_texture(
            copy_texture(&texture),
            data,
            convert::copy_layout(data_layout),
            convert::extent(size),
        );
    }

    pub fn copy_external_image_to_texture(
        &self,
        source: &CopyExternalImageSourceInfo,
        destination: CopyExternalImageDestInfo<&Texture>,
        copy_size: Extent3d,
    ) {
        if let Err(err) = self.try_copy_external_image_to_texture(source, destination, copy_size) {
            let warning = format!("rune-gpu: copying an external image failed: {err}");
            web_sys::console::warn_1(&JsValue::from_str(&warning));
        }
    }

    /// `Err` for a source with nothing in it, which a closed `ImageBitmap` or `VideoFrame` is:
    /// WebGL would throw where `wgpu` expects an answer.
    pub fn try_copy_external_image_to_texture(
        &self,
        source: &CopyExternalImageSourceInfo,
        destination: CopyExternalImageDestInfo<&Texture>,
        copy_size: Extent3d,
    ) -> Result<(), String> {
        let raw = wgpu::CopyExternalImageSourceInfo {
            source: match &source.source {
                // `v.clone()` is the browser's own: a second frame somebody has to close.
                ExternalImageSource::VideoFrame(v) => {
                    wgpu::ExternalImageSource::VideoFrame(Clone::clone(v))
                }
                ExternalImageSource::ImageBitmap(v) => wgpu::ExternalImageSource::ImageBitmap(v.clone()),
                ExternalImageSource::HTMLCanvasElement(v) => {
                    wgpu::ExternalImageSource::HTMLCanvasElement(v.clone())
                }
                ExternalImageSource::OffscreenCanvas(v) => {
                    wgpu::ExternalImageSource::OffscreenCanvas(v.clone())
                }
                ExternalImageSource::HTMLVideoElement(v) => {
                    wgpu::ExternalImageSource::HTMLVideoElement(v.clone())
                }
            },
            origin: wgpu::Origin2d { x: source.origin.x, y: source.origin.y },
            flip_y: source.flip_y,
        };
        let (width, height) = (raw.source.width(), raw.source.height());
        let right = source.origin.x.saturating_add(copy_size.width);
        let bottom = source.origin.y.saturating_add(copy_size.height);
        if right > width || bottom > height {
            return Err(format!("the source is {width}x{height}, the copy needs {right}x{bottom}"));
        }
        self.inner.raw.copy_external_image_to_texture(
            &raw,
            wgpu::CopyExternalImageDestInfo {
                texture: destination.texture.raw(),
                mip_level: destination.mip_level,
                origin: convert::origin(destination.origin),
                aspect: convert::aspect(destination.aspect),
                color_space: convert::image_color_space(destination.color_space),
                premultiplied_alpha: destination.premultiplied_alpha,
            },
            convert::extent(copy_size),
        );
        Ok(())
    }

    pub fn submit<I: IntoIterator<Item = CommandBuffer>>(&self, command_buffers: I) -> SubmissionIndex {
        let mut maps = Vec::new();
        let mut done = Vec::new();
        self.inner.raw.submit(command_buffers.into_iter().map(|commands| {
            let (raw, its_maps, its_done) = commands.take_for_submit();
            maps.extend(its_maps);
            done.extend(its_done);
            raw
        }));
        for map in maps {
            map.buffer.slice(map.offset..map.offset + map.size).map_async(map.mode, map.callback);
        }
        for callback in done {
            self.on_submitted_work_done(callback);
        }
        let index = self.inner.next_submission.get();
        self.inner.next_submission.set(index + 1);
        SubmissionIndex::new(index)
    }

    #[must_use]
    pub fn get_timestamp_period(&self) -> f32 {
        1.0
    }

    pub fn present(&self, frame: SurfaceTexture) {
        frame.present();
    }

    /// Called from a later [`Device::poll`] or [`Self::submit`], not by itself.
    pub fn on_submitted_work_done(&self, callback: impl FnOnce() + 'static) {
        let callback = OneThread::new(callback);
        self.inner.raw.on_submitted_work_done(move || callback.into_inner()());
    }
}

impl Device {
    #[must_use]
    pub fn create_buffer(&self, desc: &BufferDescriptor<Label<'_>>) -> Buffer {
        let raw = self.raw().create_buffer(&wgpu::BufferDescriptor {
            label: desc.label,
            size: desc.size,
            usage: convert::buffer_usages(desc.usage),
            mapped_at_creation: desc.mapped_at_creation,
        });
        Buffer { inner: Rc::new(BufferInner { raw, size: desc.size, usage: desc.usage }) }
    }

    #[must_use]
    pub fn create_texture(&self, desc: &TextureDescriptor<Label<'_>, &[TextureFormat]>) -> Texture {
        let view_formats: Vec<_> = desc.view_formats.iter().copied().map(convert::format).collect();
        let raw = self.raw().create_texture(&wgpu::TextureDescriptor {
            label: desc.label,
            size: convert::extent(desc.size),
            mip_level_count: desc.mip_level_count,
            sample_count: desc.sample_count,
            dimension: convert::dimension(desc.dimension),
            format: convert::format(desc.format),
            usage: convert::texture_usages(desc.usage),
            view_formats: &view_formats,
        });
        Texture {
            inner: Rc::new(TextureInner {
                raw,
                size: desc.size,
                mip_level_count: desc.mip_level_count,
                sample_count: desc.sample_count,
                dimension: desc.dimension,
                format: desc.format,
                usage: desc.usage,
            }),
        }
    }

    #[must_use]
    pub fn create_sampler(&self, desc: &SamplerDescriptor<Label<'_>>) -> Sampler {
        Sampler::new(self.raw().create_sampler(&wgpu::SamplerDescriptor {
            label: desc.label,
            address_mode_u: convert::address_mode(desc.address_mode_u),
            address_mode_v: convert::address_mode(desc.address_mode_v),
            address_mode_w: convert::address_mode(desc.address_mode_w),
            mag_filter: convert::filter(desc.mag_filter),
            min_filter: convert::filter(desc.min_filter),
            mipmap_filter: convert::mipmap_filter(desc.mipmap_filter),
            lod_min_clamp: desc.lod_min_clamp,
            lod_max_clamp: desc.lod_max_clamp,
            compare: desc.compare.map(convert::compare),
            anisotropy_clamp: desc.anisotropy_clamp.max(1),
            border_color: desc.border_color.map(convert::border_color),
        }))
    }

    #[must_use]
    pub fn create_query_set(&self, desc: &QuerySetDescriptor<Label<'_>>) -> QuerySet {
        QuerySet::new(self.raw().create_query_set(&wgpu::QuerySetDescriptor {
            label: desc.label,
            ty: convert::query_type(desc.ty),
            count: desc.count,
        }))
    }

    /// # Panics
    ///
    /// Always: callers ask for a WebGPU device (`Device::as_webgpu`) before they import a frame.
    #[must_use]
    pub fn import_external_texture_js(
        &self,
        _source: &JsValue,
        _color_space: PredefinedColorSpace,
        _label: Label<'_>,
    ) -> ExternalTexture {
        panic!("WebGL2 has no external textures; copy the frame into a texture")
    }

    /// # Panics
    ///
    /// Always, as [`Self::import_external_texture_js`].
    #[must_use]
    pub fn create_external_texture(
        &self,
        _desc: &ExternalTextureDescriptor<Label<'_>>,
        _planes: &[&TextureView],
    ) -> ExternalTexture {
        panic!("WebGL2 has no external textures; copy the frame into a texture")
    }
}
