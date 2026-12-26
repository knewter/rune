//! Instance, adapter and device over `wgpu`'s WebGL2 backend, with errors and device loss kept in
//! Rune's own [`ErrorHub`] as every native backend keeps them.

use core::cell::Cell;
use core::fmt;
use core::future::{Future, Ready, ready};
use core::num::NonZeroU64;
use core::pin::pin;
use core::task::{Context, Poll, Waker};
use std::rc::Rc;
use std::sync::Arc;

use wasm_bindgen::JsValue;

pub use crate::error_hub::{ErrorScopeGuard, UncapturedErrorHandler};
use crate::error_hub::ErrorHub;
use crate::types::{
    AdapterInfo, AllocatorReport, Backends, CreateSurfaceError, DeviceDescriptor, DeviceKey,
    DeviceLostReason, ErrorFilter, Features, InstanceDescriptor, InternalCounters, Label, Limits,
    PollError, PollStatus, PollType, PresentationTimestamp, RequestAdapterError,
    RequestAdapterOptions, RequestDeviceError, SurfaceTarget, TextureFormat, TextureFormatFeatures,
    WgslLanguageFeatures,
};

use super::convert;
use super::resources::Queue;
use super::surface::Surface;

/// Lets a callback of ours into a `wgpu` slot that asks for `Send` and `Sync`.
pub(super) struct OneThread<T>(T);

// SAFETY: this backend is built only for `wasm32-unknown-unknown` without threads (see the guard in
// `webgl/mod.rs`), where nothing can be sent anywhere.
#[allow(unsafe_code)]
unsafe impl<T> Send for OneThread<T> {}
// SAFETY: as above.
#[allow(unsafe_code)]
unsafe impl<T> Sync for OneThread<T> {}

impl<T> OneThread<T> {
    pub(super) const fn new(value: T) -> Self {
        Self(value)
    }
    /// By method, so that a closure captures the wrapper and not the field.
    pub(super) const fn get(&self) -> &T {
        &self.0
    }
    pub(super) fn into_inner(self) -> T {
        self.0
    }
}

/// `wgpu-core` answers every request before it returns; its futures only wrap the answer.
pub(super) fn answered<F: Future>(future: F) -> F::Output {
    let mut future = pin!(future);
    match future.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(output) => output,
        Poll::Pending => unreachable!("wgpu-core answers without waiting"),
    }
}

/// The browser's WebGL2 as a GPU instance.
#[derive(Clone, Debug)]
pub struct Instance {
    id: DeviceKey,
    raw: wgpu::Instance,
}

impl PartialEq for Instance {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}
impl Eq for Instance {}

impl Default for Instance {
    fn default() -> Self {
        Self::new(InstanceDescriptor::new_without_display_handle())
    }
}

impl Instance {
    #[must_use]
    pub fn new(desc: InstanceDescriptor) -> Self {
        let mut raw = wgpu::InstanceDescriptor::new_without_display_handle();
        raw.backends = wgpu::Backends::GL;
        raw.flags = wgpu::InstanceFlags::from_bits_truncate(desc.flags.bits());
        Self { id: DeviceKey::next(), raw: wgpu::Instance::new(raw) }
    }

    #[must_use]
    pub const fn enabled_backend_features() -> Backends {
        Backends::GL
    }

    /// WebGL2's adapter is the canvas's own context, so `options` must name a surface.
    pub fn request_adapter(
        &self,
        options: &RequestAdapterOptions<&Surface<'_>>,
    ) -> Ready<Result<Adapter, RequestAdapterError>> {
        let found = answered(self.raw.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: convert::power_preference(options.power_preference),
            force_fallback_adapter: options.force_fallback_adapter,
            compatible_surface: options.compatible_surface.map(Surface::raw),
            apply_limit_buckets: false,
        }));
        ready(found.map(Adapter::new).map_err(|_| RequestAdapterError::NotFound {
            active_backends: Backends::GL,
            requested_backends: Backends::GL,
            supported_backends: Backends::GL,
            no_fallback_backends: Backends::empty(),
            no_adapter_backends: Backends::GL,
            incompatible_surface_backends: Backends::empty(),
        }))
    }

    /// Takes the canvas's WebGL2 context: a canvas asked for one can have no other kind after.
    pub fn create_surface<'window>(
        &self,
        target: impl Into<SurfaceTarget<'window>>,
    ) -> Result<Surface<'window>, CreateSurfaceError> {
        let target = match target.into() {
            SurfaceTarget::Canvas(canvas) => wgpu::SurfaceTarget::Canvas(canvas),
            SurfaceTarget::OffscreenCanvas(canvas) => wgpu::SurfaceTarget::OffscreenCanvas(canvas),
            SurfaceTarget::Window(_) | SurfaceTarget::DisplayAndWindow(_) => {
                return Err(CreateSurfaceError::from_message(
                    "a WebGL2 surface needs SurfaceTarget::Canvas or SurfaceTarget::OffscreenCanvas",
                ));
            }
        };
        self.raw
            .create_surface(target)
            .map(Surface::new)
            .map_err(|err| CreateSurfaceError::from_message(err.to_string()))
    }

    #[must_use]
    pub fn wgsl_language_features(&self) -> WgslLanguageFeatures {
        WgslLanguageFeatures::empty()
    }

    /// Empty: a WebGL2 adapter exists only for a canvas.
    pub fn enumerate_adapters(&self, _backends: Backends) -> Ready<Vec<Adapter>> {
        ready(Vec::new())
    }

    #[must_use]
    pub fn poll_all(&self, _force_wait: bool) -> bool {
        self.raw.poll_all(false)
    }
}

/// The driver behind a canvas's WebGL2 context.
#[derive(Clone, Debug)]
pub struct Adapter {
    raw: wgpu::Adapter,
}

impl Adapter {
    const fn new(raw: wgpu::Adapter) -> Self {
        Self { raw }
    }

    pub(super) const fn raw(&self) -> &wgpu::Adapter {
        &self.raw
    }
    #[must_use]
    pub fn features(&self) -> Features {
        convert::from_features(self.raw.features())
    }
    #[must_use]
    pub fn limits(&self) -> Limits {
        convert::from_limits(&self.raw.limits())
    }
    #[must_use]
    pub fn get_info(&self) -> AdapterInfo {
        convert::adapter_info(self.raw.get_info())
    }
    #[must_use]
    pub fn get_texture_format_features(&self, format: TextureFormat) -> TextureFormatFeatures {
        convert::from_format_features(self.raw.get_texture_format_features(convert::format(format)))
    }
    #[must_use]
    pub fn get_presentation_timestamp(&self) -> PresentationTimestamp {
        PresentationTimestamp::INVALID_TIMESTAMP
    }
    #[must_use]
    pub fn is_surface_supported(&self, surface: &Surface<'_>) -> bool {
        self.raw.is_surface_supported(surface.raw())
    }

    pub fn request_device(
        &self,
        desc: &DeviceDescriptor<Label<'_>>,
    ) -> Ready<Result<(Device, Queue), RequestDeviceError>> {
        let missing = desc.required_features - self.features();
        if !missing.is_empty() {
            return ready(Err(RequestDeviceError::from_message(format!(
                "WebGL2 on this browser does not have the required features: {missing:?}"
            ))));
        }
        let opened = answered(self.raw.request_device(&wgpu::DeviceDescriptor {
            label: desc.label,
            required_features: convert::features(desc.required_features),
            required_limits: convert::limits(&desc.required_limits),
            ..Default::default()
        }));
        ready(match opened {
            Ok((device, queue)) => {
                let queue = Queue::new(queue);
                Ok((Device::new(device, queue.clone(), self.get_info()), queue))
            }
            Err(err) => Err(RequestDeviceError::from_message(err.to_string())),
        })
    }
}

pub(crate) struct DeviceInner {
    identity: NonZeroU64,
    raw: wgpu::Device,
    queue: Queue,
    features: Features,
    limits: Limits,
    info: AdapterInfo,
    destroyed: Cell<bool>,
    pub(crate) error_hub: Arc<ErrorHub>,
}

/// A WebGL2 context as a GPU device.
#[derive(Clone)]
pub struct Device {
    pub(crate) inner: Rc<DeviceInner>,
    /// On the handle, not in `inner`: its pipelines hold the device.
    mipmap_cache: Rc<crate::mipmap::DeviceMipmapCache>,
}

impl fmt::Debug for Device {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Device")
            .field("identity", &self.inner.identity)
            .field("lost", &self.is_lost())
            .field("error_gen", &self.error_gen())
            .finish()
    }
}

impl PartialEq for Device {
    fn eq(&self, other: &Self) -> bool {
        self.inner.identity == other.inner.identity
    }
}
impl Eq for Device {}

impl core::hash::Hash for Device {
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) {
        self.inner.identity.hash(state);
    }
}

impl Device {
    fn new(raw: wgpu::Device, queue: Queue, info: AdapterInfo) -> Self {
        let error_hub = ErrorHub::new();
        // Always one handler: without any, `wgpu` panics on an error nobody asked about.
        let hub = OneThread::new(Arc::clone(&error_hub));
        raw.on_uncaptured_error(Arc::new(move |err| hub.get().report(convert::error(err))));
        let hub = OneThread::new(Arc::clone(&error_hub));
        raw.set_device_lost_callback(move |reason, message| {
            let reason = match reason {
                wgpu::DeviceLostReason::Unknown => DeviceLostReason::Unknown,
                wgpu::DeviceLostReason::Destroyed => DeviceLostReason::Destroyed,
            };
            hub.get().mark_lost_now(reason, message);
        });
        Self {
            inner: Rc::new(DeviceInner {
                identity: DeviceKey::next().0,
                features: convert::from_features(raw.features()),
                limits: convert::from_limits(&raw.limits()),
                raw,
                queue,
                info,
                destroyed: Cell::new(false),
                error_hub,
            }),
            mipmap_cache: Rc::default(),
        }
    }

    #[inline]
    pub(crate) fn mipmap_cache(&self) -> &crate::mipmap::DeviceMipmapCache {
        &self.mipmap_cache
    }

    #[inline]
    pub(super) fn raw(&self) -> &wgpu::Device {
        &self.inner.raw
    }
    #[inline]
    pub(super) fn queue(&self) -> &Queue {
        &self.inner.queue
    }
    #[inline]
    #[must_use]
    pub fn identity(&self) -> NonZeroU64 {
        self.inner.identity
    }
    #[inline]
    #[must_use]
    pub fn key(&self) -> DeviceKey {
        DeviceKey(self.inner.identity)
    }
    #[inline]
    #[must_use]
    pub fn is_lost(&self) -> bool {
        self.inner.destroyed.get() || self.inner.error_hub.is_lost()
    }
    #[inline]
    #[must_use]
    pub fn error_gen(&self) -> u64 {
        self.inner.error_hub.error_gen()
    }
    /// `None`: there is no `GPUDevice` here.
    #[inline]
    #[must_use]
    pub const fn as_webgpu(&self) -> Option<&JsValue> {
        None
    }
    #[must_use]
    pub fn features(&self) -> Features {
        self.inner.features
    }
    #[must_use]
    pub fn limits(&self) -> Limits {
        self.inner.limits.clone()
    }
    #[must_use]
    pub fn adapter_info(&self) -> AdapterInfo {
        self.inner.info.clone()
    }

    pub fn on_uncaptured_error(&self, handler: Arc<dyn UncapturedErrorHandler>) {
        self.inner.error_hub.on_uncaptured_error(handler);
    }

    pub fn set_device_lost_callback(
        &self,
        callback: impl FnOnce(DeviceLostReason, String) + 'static,
    ) {
        self.inner.error_hub.set_device_lost_callback(Box::new(callback));
    }

    pub fn push_error_scope(&self, filter: ErrorFilter) -> ErrorScopeGuard {
        self.inner.error_hub.push_error_scope(filter)
    }

    /// Never waits, whatever `poll_type` asks: a browser's main thread cannot, and WebGL2 says so
    /// only after the task that submitted has returned.
    pub fn poll(&self, _poll_type: PollType) -> Result<PollStatus, PollError> {
        match self.inner.raw.poll(wgpu::PollType::Poll) {
            Ok(wgpu::PollStatus::QueueEmpty) => Ok(PollStatus::QueueEmpty),
            Ok(wgpu::PollStatus::WaitSucceeded) => Ok(PollStatus::WaitSucceeded),
            Ok(wgpu::PollStatus::Poll) => Ok(PollStatus::Poll),
            Err(_) => Err(PollError::Timeout),
        }
    }

    pub fn destroy(&self) {
        self.inner.destroyed.set(true);
        self.mipmap_cache.destroy();
        self.inner.raw.destroy();
    }

    #[must_use]
    pub fn get_internal_counters(&self) -> InternalCounters {
        InternalCounters::default()
    }
    #[must_use]
    pub fn generate_allocator_report(&self) -> Option<AllocatorReport> {
        None
    }

    /// Whether the browser links programs beside the main thread (`KHR_parallel_shader_compile`).
    #[must_use]
    pub fn supports_parallel_shader_compile(&self) -> bool {
        self.with_gl(|gl| gl.supports_parallel_shader_compile()).unwrap_or(false)
    }

    /// While `defer`, a pipeline is returned before its program has linked: the caller polls
    /// [`Self::poll_deferred_links`] and draws nothing with it until none is left.
    pub fn set_defer_program_links(&self, defer: bool) {
        self.with_gl(|gl| gl.set_defer_program_links(defer));
    }

    #[must_use]
    pub fn pending_deferred_links(&self) -> usize {
        self.with_gl(|gl| gl.pending_deferred_links()).unwrap_or(0)
    }

    #[must_use]
    pub fn poll_deferred_links(&self) -> DeferredLinks {
        self.with_gl(|gl| {
            let status = gl.poll_deferred_links();
            DeferredLinks {
                pending: status.pending,
                error: status.error,
                context_lost: status.context_lost,
            }
        })
        .unwrap_or_default()
    }

    #[allow(unsafe_code)]
    fn with_gl<R>(&self, read: impl FnOnce(&wgpu::hal::gles::Device) -> R) -> Option<R> {
        // SAFETY: the guard is dropped before this returns, and `read` only asks about programs
        // or sets this fork's own deferral flag; neither changes state `wgpu` tracks.
        let gl = unsafe { self.inner.raw.as_hal::<wgpu::hal::api::Gles>() }?;
        Some(read(&gl))
    }
}

/// What [`Device::poll_deferred_links`] found.
#[derive(Clone, Debug, Default)]
pub struct DeferredLinks {
    /// Programs still linking.
    pub pending: usize,
    /// The first link that failed since the last poll.
    pub error: Option<String>,
    pub context_lost: bool,
}

/// `undefined`: there is no `GPUDevice` here.
#[inline]
#[must_use]
pub fn raw_js_device(_device: &Device) -> &'static JsValue {
    thread_local! {
        static NONE: &'static JsValue = Box::leak(Box::new(JsValue::UNDEFINED));
    }
    NONE.with(|none| *none)
}
