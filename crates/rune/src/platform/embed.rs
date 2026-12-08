//! Embedded GPU surface host for native views that own their own window and frame loop:
//! `CAMetalLayer` on Apple (UIKit / SwiftUI / AppKit driven by `CADisplayLink`) and
//! `ANativeWindow` on Android (`SurfaceView` driven by `Choreographer`).

#![allow(unsafe_code)]

use std::ffi::c_void;
#[cfg(target_os = "android")]
use std::ptr::NonNull;
#[cfg(target_vendor = "apple")]
use std::sync::OnceLock;
#[cfg(target_os = "android")]
use std::sync::Mutex;
use std::sync::Arc;

use crate::compose::{Compositor, Frame};
use crate::frame::clock::FrameClock;
use crate::frame::host_step::{self, Acquire};
use crate::platform::embed_frame::{
    self, ConfigureOutcome, EmbedSurface, EmbedSurfaceEvent, EmbedSurfaceHealth, FrameSummary, OwedConfiguration, SettleStep,
};
use crate::render::{Gpu, Renderer};
use crate::runtime::{AppDriver, Env, Runtime, RuntimeCore, Waker};
use crate::time::Instant;
use crate::tooling::AppSpec;
#[cfg(target_vendor = "apple")]
use crate::tooling::runtime_for;
#[cfg(target_os = "android")]
use crate::tooling::runtime_for_configured;
use crate::window::{Missed, Presented};

#[cfg(target_vendor = "apple")]
static SHARED_GPU: OnceLock<Result<Arc<Gpu>, String>> = OnceLock::new();

#[cfg(target_vendor = "apple")]
fn shared_gpu() -> Result<Arc<Gpu>, String> {
    SHARED_GPU
        .get_or_init(|| Gpu::try_for_display(Gpu::instance(), wgpu::Features::empty()).map(Arc::new))
        .clone()
}

#[cfg(target_os = "android")]
static ANDROID_SHARED_GPU: Mutex<Option<Arc<Gpu>>> = Mutex::new(None);

#[cfg(target_os = "android")]
pub(crate) unsafe fn create_android_surface(
    instance: &wgpu::Instance,
    native_window: *mut c_void,
) -> Result<wgpu::Surface<'static>, String> {
    use winit::raw_window_handle::{
        AndroidDisplayHandle, AndroidNdkWindowHandle, RawDisplayHandle, RawWindowHandle,
    };
    let window = NonNull::new(native_window)
        .ok_or_else(|| "null ANativeWindow pointer".to_owned())?;
    let target = wgpu::SurfaceTargetUnsafe::RawHandle {
        raw_display_handle: Some(RawDisplayHandle::Android(AndroidDisplayHandle::new())),
        raw_window_handle: RawWindowHandle::AndroidNdk(AndroidNdkWindowHandle::new(window)),
    };
    // SAFETY: caller guarantees `native_window` is a valid `ANativeWindow*` that outlives
    // the returned surface until `LayerHost::detach_surface` or `LayerHost` drop.
    unsafe {
        instance
            .create_surface_unsafe(target)
            .map_err(|e| format!("create_surface_unsafe(AndroidNdk): {e}"))
    }
}

#[cfg(target_os = "android")]
pub(crate) unsafe fn android_gpu_and_surface(
    native_window: *mut c_void,
) -> Result<(Arc<Gpu>, wgpu::Surface<'static>), String> {
    let mut slot = ANDROID_SHARED_GPU
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(gpu) = slot.as_ref() {
        // SAFETY: caller guarantees `native_window` is a valid `ANativeWindow*`.
        let surface = unsafe { create_android_surface(&gpu.instance, native_window) }?;
        return Ok((Arc::clone(gpu), surface));
    }
    let instance = Gpu::instance();
    // SAFETY: caller guarantees `native_window` is a valid `ANativeWindow*`.
    let surface = unsafe { create_android_surface(&instance, native_window) }?;
    let gpu = Arc::new(Gpu::try_with_features(
        instance,
        Some(&surface),
        wgpu::Features::empty(),
    )?);
    *slot = Some(Arc::clone(&gpu));
    Ok((gpu, surface))
}

/// Warms the shared Metal device and compiles the default `Bgra8Unorm` uber pipeline on a
/// background thread so the first embedded `LayerHost` opens without shader-compile latency.
#[cfg(target_vendor = "apple")]
pub fn prewarm() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        std::thread::Builder::new().name("rune-embed-prewarm".into()).spawn(|| {
            if let Ok(gpu) = shared_gpu() {
                Renderer::try_new(&gpu.device, wgpu::TextureFormat::Bgra8Unorm).ok();
            }
        }).ok();
    });
}

/// Outcome of one [`LayerHost::frame`] pass.
#[derive(Clone, Copy, Debug, Default)]
pub struct EmbedFrame {
    /// Whether a drawable was acquired and presented.
    pub drew: bool,
    /// True while springs, reveals, pending input or live bindings need another display-link tick.
    pub animating: bool,
    /// Seconds until the next scheduled timer wake (`None` when none is pending).
    pub wake_after_secs: Option<f64>,
    /// CPU time spent stepping layout/motion and encoding GPU work, in microseconds.
    pub cpu_us: u64,
    /// Whether the only thing asking for the next tick is the compositor's own motion (an
    /// effect behind the window), not the runtime's: no spring, scroll, input or binding.
    /// A host may pace such frames below the display's rate.
    pub composing_only: bool,
    /// Only a timer woke a resting layer, and the frame it built draws what the surface already
    /// shows: no drawable was taken and nothing presented (`drew` is false), and the surface
    /// still shows this frame. A host waiting for the surface to show the frame has it.
    pub unchanged: bool,
}

const _: fn() = || {
    fn assert_copy<T: Copy>() {}
    assert_copy::<EmbedFrame>();
};

impl From<FrameSummary> for EmbedFrame {
    fn from(s: FrameSummary) -> Self {
        Self {
            drew: s.drew,
            animating: s.animating,
            wake_after_secs: s.wake_after_secs,
            cpu_us: s.cpu_us,
            composing_only: s.composing_only,
            unchanged: s.unchanged,
        }
    }
}

pub(crate) struct PreparedEmbedFrame {
    frame: wgpu::SurfaceTexture,
    target: wgpu::TextureView,
    encoder: wgpu::CommandEncoder,
    size: (u32, u32),
    format: wgpu::TextureFormat,
}

struct AttachedSurface {
    surface: wgpu::Surface<'static>,
    /// What the surface is configured with, or is owed ([`LayerHostCore::configuration`]).
    config: wgpu::SurfaceConfiguration,
}

/// Whether the GPU has finished what it was given, waiting at most
/// [`embed_frame::SETTLE_WAIT`]. A lost device panics in `Device::poll` (wgpu's
/// `handle_error_fatal`), as it would on its next submission.
fn gpu_idle(device: &wgpu::Device) -> bool {
    match device.poll(wgpu::PollType::Wait { submission_index: None, timeout: Some(embed_frame::SETTLE_WAIT) }) {
        Ok(status) => status.is_queue_empty(),
        Err(wgpu::PollError::Timeout) => false,
        // Nothing this host can name to wait on; the configuration says what is wrong.
        Err(_) => true,
    }
}

struct LayerHostCore {
    gpu: Arc<Gpu>,
    surface: Option<AttachedSurface>,
    renderer: Renderer,
    clock: FrameClock,
    suspended: bool,
    surface_health: EmbedSurfaceHealth,
    /// The configuration the surface is owed: only [`LayerHostCore::settle_configuration`], at
    /// the head of a frame, makes it.
    configuration: OwedConfiguration,
    /// The `ANativeWindow *` the surface was made from (0 for none), so a surface wgpu keeps
    /// refusing, or a lost one, can be made again from it ([`LayerHostCore::remake_surface`]).
    /// An address, so the host's auto traits do not change; valid until `detach_surface`.
    #[cfg(target_os = "android")]
    window: usize,
    /// The viewport in points and the scale the host last gave, for a surface attached without
    /// them ([`LayerHost::set_android_native_window`]).
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    viewport: (f32, f32),
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    scale: f32,
    /// Whether frames keep their alpha ([`LayerHost::set_translucent`]), across surfaces.
    #[cfg(target_os = "android")]
    translucent: bool,
    /// What the frame the surface shows drew, while the layer rests on it: a frame only a timer
    /// asked for is built first and, when it draws the same, presents nothing
    /// ([`EmbedSurface::quiet`]). Forgotten whenever the surface may not show it any more.
    presented: Option<Presented>,
}

impl LayerHostCore {
    fn from_gpu_and_surface(
        gpu: Arc<Gpu>,
        surface: wgpu::Surface<'static>,
        viewport: (f32, f32),
        scale: f32,
    ) -> Result<(Self, (f32, f32), f32, Instant), String> {
        let scale = scale.max(1.0);
        let max_dim = gpu.device.limits().max_texture_dimension_2d.max(1);
        let px_w = ((viewport.0.max(1.0) * scale).round() as u32).clamp(1, max_dim);
        let px_h = ((viewport.1.max(1.0) * scale).round() as u32).clamp(1, max_dim);
        let srgb_blend = true;
        let (config, _) = crate::window::surface_config(&surface, &gpu.adapter, (px_w, px_h), srgb_blend, false)
            .ok_or_else(|| "embedded native surface has no supported wgpu surface configuration".to_owned())?;
        // Not configured here: the first frame makes it (`settle_configuration`), where a
        // refusal is tried again rather than failing the layer for good.
        let target_format = config.format.remove_srgb_suffix();
        let mut renderer = Renderer::try_new(&gpu.device, target_format)?;
        renderer.attach_gpu(&gpu);
        renderer.set_srgb_blend(true);
        let size = (px_w as f32 / scale, px_h as f32 / scale);
        let now = crate::time::now();
        let core = Self {
            gpu,
            surface: Some(AttachedSurface { surface, config }),
            renderer,
            clock: FrameClock::new(now),
            suspended: viewport.0 <= 0.0 || viewport.1 <= 0.0,
            surface_health: EmbedSurfaceHealth::default(),
            configuration: OwedConfiguration::first(),
            #[cfg(target_os = "android")]
            window: 0,
            viewport: size,
            scale,
            #[cfg(target_os = "android")]
            translucent: false,
            presented: None,
        };
        Ok((core, size, scale, now))
    }

    #[cfg(target_vendor = "apple")]
    unsafe fn from_core_animation_layer(
        layer: *mut c_void,
        viewport: (f32, f32),
        scale: f32,
    ) -> Result<(Self, (f32, f32), f32, Instant), String> {
        if layer.is_null() {
            return Err("null CAMetalLayer pointer".into());
        }
        let gpu = shared_gpu()?;
        // SAFETY: caller guarantees non-null `layer` is a valid `CAMetalLayer` outliving this surface on an allowed thread.
        let surface = unsafe {
            gpu.instance
                .create_surface_unsafe(wgpu::SurfaceTargetUnsafe::CoreAnimationLayer(layer))
                .map_err(|e| format!("create_surface_unsafe: {e}"))?
        };
        Self::from_gpu_and_surface(gpu, surface, viewport, scale)
    }

    #[cfg(target_os = "android")]
    unsafe fn from_native_window(
        native_window: *mut c_void,
        viewport: (f32, f32),
        scale: f32,
    ) -> Result<(Self, (f32, f32), f32, Instant), String> {
        // SAFETY: caller guarantees `native_window` is a valid `ANativeWindow*` outliving this surface until detached.
        let (gpu, surface) = unsafe { android_gpu_and_surface(native_window) }?;
        let (mut core, size, scale, now) = Self::from_gpu_and_surface(gpu, surface, viewport, scale)?;
        core.window = native_window as usize;
        Ok((core, size, scale, now))

    }

    fn configure_runtime(&mut self, rt: &mut RuntimeCore, now: Instant) {
        rt.set_srgb_blend(true);
        rt.set_os_drag(false);
        rt.set_pointer_lock_supported(false);
        rt.wall_start = Some(now);
        rt.frame.set_record_events(false);
        if let Some(attached) = &self.surface {
            let target_format = if rt.srgb_blend() {
                attached.config.format.remove_srgb_suffix()
            } else {
                attached.config.format
            };
            crate::window::rebuild_renderer_core(&self.gpu.device, &mut self.renderer, target_format, rt);
        }
    }

    fn detach_surface(&mut self) {
        self.presented = None;
        self.surface = None;
        self.suspended = true;
        self.configuration = OwedConfiguration::default();
        #[cfg(target_os = "android")]
        {
            self.window = 0;
        }
    }

    #[cfg(target_os = "android")]
    unsafe fn attach_native_window(
        &mut self,
        rt: &mut RuntimeCore,
        native_window: *mut c_void,
        viewport: (f32, f32),
        scale: f32,
    ) -> Result<(), String> {
        // Drop any previous swapchain before creating a new surface.
        self.presented = None;
        self.surface = None;
        self.window = 0;
        // SAFETY: caller guarantees `native_window` is a valid `ANativeWindow*` outliving this surface until detached.
        let surface = unsafe { create_android_surface(&self.gpu.instance, native_window) }?;
        let scale = scale.max(1.0);
        let max_dim = self.gpu.device.limits().max_texture_dimension_2d.max(1);
        let px_w = ((viewport.0.max(1.0) * scale).round() as u32).clamp(1, max_dim);
        let px_h = ((viewport.1.max(1.0) * scale).round() as u32).clamp(1, max_dim);
        let srgb_blend = rt.srgb_blend();
        let (config, _) = crate::window::surface_config(&surface, &self.gpu.adapter, (px_w, px_h), srgb_blend, false)
            .ok_or_else(|| "Android ANativeWindow has no supported wgpu surface configuration".to_owned())?;
        // Configured by the next frame (`settle_configuration`), once: configuring here, inside
        // Android's `surfaceCreated`, waited on the GPU while the old window's last frames were
        // still on it, and the host's resize that follows would configure it a second time.
        let target_format = if srgb_blend {
            config.format.remove_srgb_suffix()
        } else {
            config.format
        };
        crate::window::rebuild_renderer_core(&self.gpu.device, &mut self.renderer, target_format, rt);
        self.surface = Some(AttachedSurface { surface, config });
        self.window = native_window as usize;
        self.configuration = OwedConfiguration::first();
        self.surface_health.step(EmbedSurfaceEvent::Resized);
        self.suspended = viewport.0 <= 0.0 || viewport.1 <= 0.0;
        (self.viewport, self.scale) = ((px_w as f32 / scale, px_h as f32 / scale), scale);
        rt.set_viewport(self.viewport, scale);
        // A window that was translucent stays so on its next surface.
        if self.translucent {
            self.set_translucent(rt, true);
        }
        Ok(())
    }

    /// Whether frames keep their alpha; see [`LayerHost::set_translucent`].
    #[cfg(target_os = "android")]
    fn set_translucent(&mut self, rt: &mut RuntimeCore, on: bool) -> bool {
        self.translucent = on;
        let Some(attached) = &mut self.surface else {
            return false;
        };
        let caps = attached.surface.get_capabilities(&self.gpu.adapter);
        // Rune composes premultiplied, which is what Android blends: `PreMultiplied` where the
        // driver names it, else `Inherit` (SurfaceFlinger's own premultiplied blend).
        let wanted = on
            .then(|| [wgpu::CompositeAlphaMode::PreMultiplied, wgpu::CompositeAlphaMode::Inherit].into_iter().find(|mode| caps.alpha_modes.contains(mode)))
            .flatten();
        let resting = crate::window::surface_config(&attached.surface, &self.gpu.adapter, (attached.config.width, attached.config.height), rt.srgb_blend(), false)
            .map_or(attached.config.alpha_mode, |(config, _)| config.alpha_mode);
        let mode = wanted.unwrap_or(resting);
        if attached.config.alpha_mode != mode {
            attached.config.alpha_mode = mode;
            self.configuration.owe();
            self.presented = None;
        }
        rt.transparent = wanted.is_some();
        rt.invalidate();
        wanted.is_some()
    }

    /// Whether the surface is owed a configuration the next frame makes.
    fn reconfigure_owed(&self) -> bool {
        self.surface.is_some() && self.configuration.is_owed()
    }

    /// Makes an owed configuration ([`OwedConfiguration`]) at the head of a frame, after letting
    /// the GPU drain, without wgpu's panic. Returns whether the frame may acquire and draw:
    /// false while the configuration is still owed (the GPU still busy, or a refusal), and the
    /// frame asks for the next. No drawable is held here, so none outlives a configuration.
    fn settle_configuration(&mut self) -> bool {
        let Some(attached) = &self.surface else {
            return true;
        };
        let device = &self.gpu.device;
        match self.configuration.step(|| gpu_idle(device)) {
            SettleStep::Draw => return true,
            SettleStep::Wait => return false,
            SettleStep::Configure => {}
        }
        // A configured surface shows nothing it was shown before.
        self.presented = None;
        let taken = match crate::window::configure(&attached.surface, &self.gpu, &attached.config) {
            Ok(()) => true,
            Err(error) => {
                eprintln!("rune: the surface was not configured, and is tried again: {error}");
                false
            }
        };
        match self.configuration.configured(taken) {
            ConfigureOutcome::Draw => {
                self.surface_health.step(EmbedSurfaceEvent::Resized);
                true
            }
            ConfigureOutcome::Wait => false,
            ConfigureOutcome::Remake => {
                #[cfg(target_os = "android")]
                self.remake_surface();
                false
            }
        }
    }

    /// Makes the surface again from the window it draws into, with the configuration it had,
    /// owing it: for a surface wgpu keeps refusing, or one it reports lost. A surface that
    /// cannot be made again is dropped, and frames draw nothing until the host's next window.
    #[cfg(target_os = "android")]
    fn remake_surface(&mut self) {
        let Some(old) = self.surface.take() else { return };
        self.presented = None;
        let config = old.config;
        // The old swapchain goes before a new one is made on the same window.
        drop(old.surface);
        // SAFETY: `self.window` is the `ANativeWindow*` the host attached and holds until it
        // detaches the surface, which clears it; `create_android_surface` refuses null.
        match unsafe { create_android_surface(&self.gpu.instance, self.window as *mut c_void) } {
            Ok(surface) => {
                eprintln!("rune: the surface kept refusing its configuration and was made again");
                self.surface = Some(AttachedSurface { surface, config });
                self.configuration.owe();
            }
            Err(error) => {
                eprintln!("rune: the surface could not be made again: {error}");
                self.configuration = OwedConfiguration::default();
            }
        }
    }

    fn resize(&mut self, rt: &mut RuntimeCore, viewport: (f32, f32), scale: f32) {
        if viewport.0 <= 0.0 || viewport.1 <= 0.0 {
            self.suspended = true;
            return;
        }
        let scale = scale.max(1.0);
        let max_dim = self.gpu.device.limits().max_texture_dimension_2d.max(1);
        let px_w = ((viewport.0 * scale).round() as u32).clamp(1, max_dim);
        let px_h = ((viewport.1 * scale).round() as u32).clamp(1, max_dim);
        if let Some(attached) = &mut self.surface {
            self.suspended = false;
            self.surface_health.step(EmbedSurfaceEvent::Resized);
            // Owed, not made: the next frame configures it before it draws (a frame drawn at the
            // old size would be presented stretched), so Android's `surfaceChanged` never waits
            // on the GPU, and the several sizes of a rotation configure once.
            if attached.config.width != px_w || attached.config.height != px_h {
                attached.config.width = px_w;
                attached.config.height = px_h;
                self.configuration.owe();
                self.presented = None;
            }
        }
        (self.viewport, self.scale) = ((px_w as f32 / scale, px_h as f32 / scale), scale);
        rt.set_viewport(self.viewport, scale);
    }

    /// Acquires the next drawable. `Outdated` owes the surface its configuration, which the
    /// next frame makes after the GPU drains, rather than configuring here with the frame's
    /// work just submitted; `Lost` makes the surface again from its window on Android. Either
    /// is an `Outdated` miss to [`EmbedSurfaceHealth`], which asks for the next frame.
    fn acquire(&mut self) -> Acquire<wgpu::SurfaceTexture> {
        let Some(attached) = &self.surface else {
            return Acquire::Missed(Missed::Unconfigured);
        };
        match attached.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(f) | wgpu::CurrentSurfaceTexture::Suboptimal(f) => Acquire::Ready(f),
            wgpu::CurrentSurfaceTexture::Outdated => {
                self.presented = None;
                self.configuration.owe();
                Acquire::Missed(Missed::Outdated)
            }
            wgpu::CurrentSurfaceTexture::Lost => {
                self.presented = None;
                #[cfg(target_os = "android")]
                self.remake_surface();
                #[cfg(not(target_os = "android"))]
                self.configuration.owe();
                Acquire::Missed(Missed::Outdated)
            }
            _ => Acquire::Missed(Missed::Timeout),
        }
    }

    fn reblend(&mut self, rt: &mut RuntimeCore) -> bool {
        let Some(attached) = &mut self.surface else {
            return false;
        };
        let mut alpha = None;
        crate::window::reblend_core(&attached.surface, &self.gpu, &mut attached.config, &mut self.renderer, &mut alpha, rt)
    }

    fn prepare_draw(&mut self, rt: &mut RuntimeCore, frame: wgpu::SurfaceTexture) -> PreparedEmbedFrame {
        let attached = self.surface.as_ref().expect("surface attached when drawable was acquired");
        let target_format = if rt.srgb_blend() {
            attached.config.format.remove_srgb_suffix()
        } else {
            attached.config.format
        };
        let target = frame.texture.create_view(&wgpu::TextureViewDescriptor {
            format: (target_format != attached.config.format).then_some(target_format),
            ..Default::default()
        });
        let size = (attached.config.width, attached.config.height);
        host_step::prepare_gpu_resources(&mut self.renderer, &self.gpu, rt, size, true);
        let encoder = self.gpu.device.create_command_encoder(&Default::default());
        PreparedEmbedFrame { frame, target, encoder, size, format: target_format }
    }

    fn draw_default(&mut self, rt: &mut RuntimeCore, prepared: &mut PreparedEmbedFrame) {
        let clear = rt.clear_color();
        host_step::draw_ui(&mut self.renderer, &self.gpu, &mut prepared.encoder, &prepared.target, rt, prepared.size, clear);
    }

    fn submit_and_present(&mut self, prepared: PreparedEmbedFrame) -> Instant {
        self.renderer.submit(&self.gpu.queue, prepared.encoder);
        self.gpu.queue.present(prepared.frame);
        crate::render::gpu_events::presented();
        if !self.gpu.is_lost() {
            self.renderer.warm_effects(&self.gpu.device);
        }
        crate::time::now()
    }
}

/// Drives one Rune [`Runtime`] and [`Renderer`] directly onto an embedded native surface
/// (`CAMetalLayer` on Apple, `ANativeWindow` on Android).
///
/// Pause frame ticks while the host app is backgrounded or after [`Self::detach_surface`]:
/// Metal forbids drawable acquisition after `didEnterBackground`, and Android destroys the
/// underlying `ANativeWindow` across `surfaceDestroyed` / `surfaceCreated`.
pub struct LayerHost<S: 'static> {
    core: LayerHostCore,
    compositor: Option<Box<dyn Compositor<S>>>,
    rt: Runtime<S>,
    /// Why frames were or were not quiet, since [`Self::quiet_report`] last took it.
    quiet_tally: std::collections::BTreeMap<&'static str, u32>,
}

impl<S: 'static> LayerHost<S> {
    /// Attaches a new Rune runtime and Metal surface to `layer` (`CAMetalLayer *`), blending in
    /// sRGB space (`srgb_blend = true`, matching Apple's native text compositing).
    ///
    /// # Safety
    /// `layer` must be a valid `CAMetalLayer` pointer that outlives this `LayerHost` (until
    /// [`Self::detach_surface`] or drop), and surface creation / presentation must run on a
    /// thread allowed to touch that layer (the UI thread).
    #[cfg(target_vendor = "apple")]
    pub unsafe fn from_core_animation_layer(
        layer: *mut c_void,
        spec: &AppSpec<S>,
        state: S,
        viewport: (f32, f32),
        scale: f32,
        dark: bool,
        wake: Waker,
    ) -> Result<Self, String> {
        // SAFETY: caller upholds `from_core_animation_layer`'s safety contract.
        let (mut core, size, scale, now) = unsafe { LayerHostCore::from_core_animation_layer(layer, viewport, scale) }?;
        #[cfg(target_os = "ios")]
        let text_scale_wake = wake.clone();
        let mut rt = runtime_for(spec, state, size, Env::new(dark, scale), wake);
        #[cfg(target_os = "ios")]
        {
            rt.set_touch_controls(true);
            rt.set_system_text_scale(crate::platform::text_scale::current());
            crate::platform::text_scale::follow_waker(text_scale_wake);
        }
        core.configure_runtime(rt.core_mut(), now);
        Ok(Self { core, compositor: None, rt, quiet_tally: Default::default() })
    }

    /// Attaches a new Rune runtime and GPU surface to an Android `ANativeWindow *`.
    ///
    /// # Safety
    /// `native_window` must be a valid `ANativeWindow` pointer that outlives the attached
    /// surface (call [`Self::detach_surface`] before `ANativeWindow_release` or returning from
    /// `SurfaceHolder.Callback.surfaceDestroyed`).
    #[cfg(target_os = "android")]
    pub unsafe fn from_native_window(
        native_window: *mut c_void,
        spec: &AppSpec<S>,
        state: S,
        viewport: (f32, f32),
        scale: f32,
        dark: bool,
        wake: Waker,
    ) -> Result<Self, String> {
        // SAFETY: caller upholds `from_native_window`'s safety contract.
        unsafe { Self::from_native_window_configured(native_window, spec, state, viewport, scale, dark, wake, None) }
    }

    #[cfg(target_os = "android")]
    pub(crate) unsafe fn from_native_window_configured(
        native_window: *mut c_void,
        spec: &AppSpec<S>,
        state: S,
        viewport: (f32, f32),
        scale: f32,
        dark: bool,
        wake: Waker,
        config: Option<crate::app::RuntimeConfig<S>>,
    ) -> Result<Self, String> {
        // SAFETY: caller guarantees `native_window` is a valid `ANativeWindow*` until detached.
        let (mut core, size, scale, now) = unsafe { LayerHostCore::from_native_window(native_window, viewport, scale) }?;
        let mut rt = runtime_for_configured(spec, state, size, Env::new(dark, scale), wake, config);
        rt.set_touch_controls(true);
        rt.core_mut().host.open_urls_natively = true;
        rt.core_mut().host.text_menus = true;
        core.configure_runtime(rt.core_mut(), now);
        Ok(Self { core, compositor: None, rt, quiet_tally: Default::default() })
    }

    /// [`from_native_window`](Self::from_native_window) for a host that is not Rune's own
    /// `dev.rune.RuneView`: an app's own `SurfaceView` and activity, which feed input, links and
    /// text menus themselves. The runtime is made as on any embedded layer, without the
    /// services `RuneView` answers over JNI (links opened natively, the platform's text menus)
    /// and without touch controls reported; the host turns on what it provides
    /// ([`Runtime::set_touch_controls`]).
    ///
    /// # Safety
    /// `window` must be a valid `ANativeWindow` pointer until
    /// [`set_android_native_window`](Self::set_android_native_window) replaces it or this
    /// `LayerHost` is dropped: call that with null from `surfaceDestroyed`.
    #[cfg(target_os = "android")]
    pub unsafe fn from_android_native_window(
        window: *mut c_void,
        spec: &AppSpec<S>,
        state: S,
        viewport: (f32, f32),
        scale: f32,
        dark: bool,
        wake: Waker,
    ) -> Result<Self, String> {
        // SAFETY: caller guarantees `window` is a valid `ANativeWindow*` until detached.
        let (mut core, size, scale, now) = unsafe { LayerHostCore::from_native_window(window, viewport, scale) }?;
        let mut rt = runtime_for_configured(spec, state, size, Env::new(dark, scale), wake, None);
        // A phone's finger conventions, which this host has always had: a long press selects,
        // Rune draws the selection's handles, a drag never selects, a finger never hovers.
        rt.set_phone_touch(true);
        core.configure_runtime(rt.core_mut(), now);
        Ok(Self { core, compositor: None, rt, quiet_tally: Default::default() })
    }

    /// Draws into `window` from now on, keeping the runtime, at the viewport and scale the host
    /// last gave; null drops the surface ([`detach_surface`](Self::detach_surface)), and frames
    /// draw nothing until the next window. Android destroys an app's `Surface` whenever it
    /// leaves the foreground.
    ///
    /// # Safety
    /// As [`from_android_native_window`](Self::from_android_native_window).
    #[cfg(target_os = "android")]
    pub unsafe fn set_android_native_window(&mut self, window: *mut c_void) -> Result<(), String> {
        if window.is_null() {
            self.core.detach_surface();
            return Ok(());
        }
        let (viewport, scale) = (self.core.viewport, self.core.scale);
        // SAFETY: caller upholds `set_android_native_window`'s safety contract.
        unsafe { self.core.attach_native_window(self.rt.core_mut(), window, viewport, scale) }
    }

    /// Whether frames keep their alpha, for a window Android shows over another app (a sheet
    /// over a scrim): the swapchain composites what is under the pixels Rune leaves clear, and
    /// the runtime clears to nothing. The window's own `Surface` must already be translucent
    /// (`PixelFormat.TRANSLUCENT`). Returns whether the surface composites alpha; where it
    /// can't, or while no surface is attached, frames stay opaque. A later surface keeps it.
    #[cfg(target_os = "android")]
    pub fn set_translucent(&mut self, on: bool) -> bool {
        self.core.set_translucent(self.rt.core_mut(), on)
    }

    /// The system bars, display cutout and soft keyboard over the view, in points (top, right,
    /// bottom, left), as [`Cx::safe_area`](crate::Cx::safe_area) reports them
    /// ([`Runtime::set_safe_area`]). The view runs again when they change.
    pub fn set_safe_area(&mut self, insets: [f32; 4]) {
        self.rt.core_mut().set_safe_area(insets);
    }

    /// Lets the embedding host show the file dialogs handlers ask for ([`Tx::open_file`],
    /// [`Tx::save_file`], [`Tx::open_folder`]) with its platform's own pickers (Android's
    /// document pickers), instead of each being refused. The host takes each request with
    /// [`LayerHost::take_file_dialog`] after a frame and answers it with
    /// [`LayerHost::answer_file_dialog`].
    ///
    /// [`Tx::open_file`]: crate::Tx::open_file
    /// [`Tx::save_file`]: crate::Tx::save_file
    /// [`Tx::open_folder`]: crate::Tx::open_folder
    pub fn host_file_dialogs(&mut self, hosted: bool) {
        self.rt.core_mut().host.file_dialogs = hosted;
    }

    /// The file dialog a handler asked for and the host has not shown yet, marked shown: its
    /// id, kind and options. One at a time; nothing while one shows. Whether it takes several
    /// files ([`Tx::open_files`](crate::Tx::open_files)) is [`Runtime::file_dialog_multiple`],
    /// read before this.
    pub fn take_file_dialog(&mut self) -> Option<(u64, crate::FileDialogKind, crate::FileDialogOptions)> {
        self.rt.core_mut().take_file_dialog().map(|(id, kind, _, options)| (id, kind, options))
    }

    /// Answers dialog `id` with the chosen path, `Ok(None)` for a cancel, or the reason it could
    /// not show; its callback runs on the next frame.
    pub fn answer_file_dialog(&mut self, id: u64, result: crate::FileDialogResult) {
        self.rt.core_mut().answer_file_dialog(id, result.map(crate::file_dialog::DialogAnswer::Single));
        self.rt.invalidate();
    }

    /// [`answer_file_dialog`](Self::answer_file_dialog) with every path chosen, for a dialog
    /// that takes several.
    pub fn answer_file_dialog_files(&mut self, id: u64, result: crate::FileDialogFilesResult) {
        self.rt.core_mut().answer_file_dialog(id, result.map(crate::file_dialog::DialogAnswer::Many));
        self.rt.invalidate();
    }

    /// Whether the window needs another frame to show its state: what [`EmbedFrame::animating`]
    /// said, asked again after the host changed the runtime itself since that frame
    /// ([`Runtime::update`], [`Runtime::invalidate`], input).
    ///
    /// A compositor's motion counts only while there is a surface to show it on: with none (the
    /// app in the background, the screen off) nobody sees it move, and asking for frames for it
    /// would tick the display for nothing.
    pub fn wants_frame(&self) -> bool {
        (self.visible() && self.compositor.as_ref().is_some_and(|c| c.animating()))
            || self.core.reconfigure_owed()
            || self.rt.core().wants_frame()
    }

    /// Whether frames can be shown: a surface is attached and the host is not suspended.
    pub fn visible(&self) -> bool {
        self.core.surface.is_some() && !self.core.suspended
    }

    /// Detaches and drops the active GPU swapchain surface while keeping the Rune [`Runtime`],
    /// app state, GPU device, and renderer alive. Call this before the host destroys its native
    /// surface (for example, inside Android's `surfaceDestroyed` before `ANativeWindow_release`).
    pub fn detach_surface(&mut self) {
        self.core.detach_surface();
    }

    /// Whether a native GPU surface is currently attached.
    pub fn has_surface(&self) -> bool {
        self.core.surface.is_some()
    }

    /// Reattaches a fresh Android `ANativeWindow *` after [`Self::detach_surface`], keeping
    /// the existing [`Runtime`] and app state intact.
    ///
    /// # Safety
    /// `native_window` must be a valid `ANativeWindow` pointer that outlives the attached
    /// surface until the next [`Self::detach_surface`] or drop.
    #[cfg(target_os = "android")]
    pub unsafe fn attach_native_window(
        &mut self,
        native_window: *mut c_void,
        viewport: (f32, f32),
        scale: f32,
    ) -> Result<(), String> {
        // SAFETY: caller upholds `attach_native_window`'s safety contract.
        unsafe { self.core.attach_native_window(self.rt.core_mut(), native_window, viewport, scale) }
    }

    /// Attaches a custom [`Compositor`] (e.g. for [`El::effect`](crate::El::effect) shader passes)
    /// and turns on `Runtime::track_marks` so `rt.marks` aligns with `rt.instances`.
    pub fn with_compositor(mut self, compositor: impl Compositor<S>) -> Self {
        self.rt.track_marks = true;
        self.compositor = Some(Box::new(compositor));
        self
    }

    pub fn runtime(&self) -> &Runtime<S> {
        &self.rt
    }

    pub fn runtime_mut(&mut self) -> &mut Runtime<S> {
        &mut self.rt
    }

    /// Takes the haptics handlers asked for (`Tx::haptic`), oldest first, for the host to play:
    /// Rune does not link UIKit or call platform feedback generators from `LayerHost` because
    /// iOS 17.5+ `UIFeedbackGenerator(view:)` and Android `View.performHapticFeedback` require
    /// the host's native view on the main thread. Drain after each [`Self::frame`] (and after
    /// out-of-frame `Runtime::update` calls if desired). Identical haptics within 30 ms on the
    /// runtime clock are coalesced and at most 32 are retained (oldest dropped first).
    pub fn take_haptics(&mut self) -> Vec<crate::Haptic> {
        self.rt.take_haptics()
    }

    /// Updates the viewport in points and display scale. When a surface is attached and its
    /// clamped device-pixel dimensions change, the swapchain is owed a configuration that the
    /// next [`Self::frame`] makes; nothing here waits on the GPU.
    pub fn resize(&mut self, viewport: (f32, f32), scale: f32) {
        self.core.resize(self.rt.core_mut(), viewport, scale);
    }

    /// Steps animations and layout to `Instant::now()` and presents one frame, following the
    /// shared [`crate::frame::host_step`] order. Returns `drew: false` when suspended or detached.
    pub fn frame(&mut self) -> EmbedFrame {
        #[cfg(target_os = "ios")]
        self.rt.set_system_text_scale(crate::platform::text_scale::cached());
        // An owed configuration (a new surface or size, an alpha change, an `Outdated`
        // drawable, a refusal) is made before anything is drawn into the surface, once the GPU
        // has drained; until then the frame draws nothing and asks for the next.
        if !self.core.suspended && !self.core.settle_configuration() {
            return EmbedFrame { animating: true, ..EmbedFrame::default() };
        }
        embed_frame::run_embed_frame(self).into()
    }

    /// The host needs the next frame drawn and presented whatever it draws (Android's
    /// `surfaceRedrawNeeded`): the frame the surface last showed is forgotten, so a quiet frame
    /// does not stand in for it.
    pub fn redraw_needed(&mut self) {
        self.core.presented = None;
    }

    /// How many frames since the last report went each way through the quiet path (taken and
    /// unchanged, or why not), for a host's diagnostics; resets the count.
    pub fn quiet_report(&mut self) -> String {
        let tally = std::mem::take(&mut self.quiet_tally);
        tally.iter().map(|(why, n)| format!("{why}={n}")).collect::<Vec<_>>().join(" ")
    }

    fn tally(&mut self, why: &'static str) {
        *self.quiet_tally.entry(why).or_default() += 1;
    }
}

impl<S: 'static> EmbedSurface for LayerHost<S> {
    type Drawable = wgpu::SurfaceTexture;
    type Prepared = PreparedEmbedFrame;

    fn suspended(&self) -> bool { self.core.suspended || self.core.surface.is_none() }
    fn surface_health_mut(&mut self) -> &mut EmbedSurfaceHealth { &mut self.core.surface_health }
    fn renderer_srgb_blend(&self) -> bool { self.core.renderer.srgb_blend() }
    fn rt_srgb_blend(&self) -> bool { self.rt.core().srgb_blend() }
    fn reblend(&mut self) -> bool { self.core.reblend(self.rt.core_mut()) }
    fn acquire(&mut self) -> Acquire<wgpu::SurfaceTexture> { self.core.acquire() }
    fn prepare(&mut self, drawable: wgpu::SurfaceTexture) -> PreparedEmbedFrame {
        self.core.prepare_draw(self.rt.core_mut(), drawable)
    }
    fn compositor_animating(&self) -> bool { self.compositor.as_ref().is_some_and(|c| c.animating()) }

    fn render(&mut self, prepared: &mut PreparedEmbedFrame, dt: f64, update_ms: f64) -> bool {
        if let Some(comp) = &mut self.compositor {
            let mut f = Frame {
                device: &self.core.gpu.device,
                queue: &self.core.gpu.queue,
                encoder: &mut prepared.encoder,
                target: &prepared.target,
                format: prepared.format,
                size: prepared.size,
                dt,
                update_ms,
                rt: &mut self.rt,
                ui: &mut self.core.renderer,
            };
            comp.render(&mut f);
            comp.animating()
        } else {
            self.core.draw_default(self.rt.core_mut(), prepared);
            false
        }
    }

    fn submit_and_present(&mut self, prepared: PreparedEmbedFrame) -> Instant {
        self.core.submit_and_present(prepared)
    }

    fn clock_and_rt_mut(&mut self) -> (&mut FrameClock, &mut RuntimeCore) {
        (&mut self.core.clock, self.rt.core_mut())
    }

    fn with_driver<R>(&mut self, f: impl FnOnce(&mut FrameClock, &mut RuntimeCore, &mut dyn AppDriver) -> R) -> R {
        let (rt, mut app) = self.rt.split_mut();
        f(&mut self.core.clock, rt, &mut app)
    }

    fn quiet(&mut self) -> bool {
        let rt = self.rt.core();
        let why = if self.core.presented.is_none() {
            "loud: nothing presented at rest"
        } else if self.core.reconfigure_owed() {
            "loud: configuration owed"
        } else if rt.has_pending_input() {
            "loud: input"
        } else if self.core.renderer.srgb_blend() != rt.srgb_blend() {
            "loud: blend"
        } else if self.compositor_animating() {
            "loud: compositor moving"
        } else {
            ""
        };
        if why.is_empty() {
            true
        } else {
            self.tally(why);
            false
        }
    }

    fn unchanged(&mut self, animating: bool) -> bool {
        let (Some(presented), Some(attached)) = (&self.core.presented, &self.core.surface) else {
            self.tally("quiet: drew, nothing presented");
            return false;
        };
        let differs = presented.differs_core(self.rt.core(), &attached.config, animating);
        let why = if self.core.renderer.srgb_blend() != self.rt.core().srgb_blend() {
            "quiet: drew, blend"
        } else if !differs.is_empty() {
            match differs {
                "animating" => "quiet: drew, animating",
                "input" => "quiet: drew, input",
                "live" => "quiet: drew, live",
                "instances" => "quiet: drew, instances",
                "instance count" => "quiet: drew, instance count",
                "atlas dirty" => "quiet: drew, atlas dirty",
                "atlas rasterized" => "quiet: drew, atlas rasterized",
                "images dirty" => "quiet: drew, images dirty",
                "surfaces" => "quiet: drew, surfaces",
                _ => "quiet: drew, target",
            }
        } else if !self.compositor.as_ref().is_none_or(|comp| comp.redraws_same(&self.rt)) {
            "quiet: drew, compositor"
        } else {
            "quiet: unchanged"
        };
        self.tally(why);
        why == "quiet: unchanged"
    }

    fn record_presented(&mut self, moving: bool) {
        let Some(attached) = &self.core.surface else {
            self.core.presented = None;
            return;
        };
        // The instances are kept whether or not a compositor drew: one that can say it would
        // draw the same over them (`Compositor::redraws_same`) lets a quiet frame rest on them.
        let rests = Presented::settle_core(&mut self.core.presented, self.rt.core(), &attached.config, moving, None, true, false);
        let rt = self.rt.core();
        let why = if rests {
            "presented, rests"
        } else if moving {
            "presented, moving"
        } else if rt.stale() {
            "presented, stale"
        } else if rt.live_pending() {
            "presented, live"
        } else {
            "presented, other"
        };
        self.tally(why);
    }
}

#[cfg(target_os = "android")]
fn android_target(window: *mut c_void) -> Option<wgpu::SurfaceTargetUnsafe> {
    use winit::raw_window_handle::{AndroidDisplayHandle, AndroidNdkWindowHandle};
    Some(wgpu::SurfaceTargetUnsafe::RawHandle {
        raw_display_handle: Some(AndroidDisplayHandle::new().into()),
        raw_window_handle: AndroidNdkWindowHandle::new(std::ptr::NonNull::new(window)?).into(),
    })
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;

    use objc2::{
        msg_send,
        rc::Retained,
        runtime::{AnyClass, AnyObject},
    };

    use super::LayerHost;
    use crate::compose::{Compositor, Frame};
    use crate::render::KIND_EFFECT;
    use crate::tooling::AppSpec;
    use crate::{Cx, El, col, effect};

    struct MarkProbe(Arc<AtomicU32>);

    impl Compositor<()> for MarkProbe {
        fn render(&mut self, f: &mut Frame<'_, ()>) {
            for (idx, inst) in f.rt.instances.iter().enumerate() {
                if inst.params[1] == KIND_EFFECT {
                    self.0.store(f.rt.marks.get(idx).copied().unwrap_or(0), Ordering::Relaxed);
                }
            }
            f.draw_ui();
        }
    }

    #[test]
    fn layer_host_runs_compositor_with_tracked_marks() {
        // SAFETY: `CAMetalLayer` is a QuartzCore class whose `+new` returns a retained instance.
        let layer: Retained<AnyObject> = unsafe { msg_send![AnyClass::get(c"CAMetalLayer").expect("QuartzCore"), new] };
        let seen = Arc::new(AtomicU32::new(0));
        let view = |_: &(), _: &mut Cx<()>| -> El { col().size(120.0, 80.0).child(effect(42).size(60.0, 20.0)) };
        let spec = AppSpec::new("embed-test", (120.0, 80.0), || (), view);
        // SAFETY: `layer` is a valid retained `CAMetalLayer` owned by this test and outlives `host` (dropped before `layer`).
        let host = unsafe {
            LayerHost::from_core_animation_layer(
                Retained::as_ptr(&layer) as *mut std::ffi::c_void,
                &spec,
                (),
                (120.0, 80.0),
                2.0,
                true,
                Arc::new(|| {}),
            )
        };
        let Ok(mut host) = host else { return };
        host = host.with_compositor(MarkProbe(seen.clone()));
        let out = host.frame();
        assert!(out.drew);
        assert_eq!(seen.load(Ordering::Relaxed), 42);
    }

    #[test]
    fn layer_host_compositor_receives_instance_and_adapter() {
        use std::sync::Mutex;
        #[derive(Default)]
        struct Seen {
            has_instance: bool,
            adapter_info: Option<wgpu::AdapterInfo>,
            device_info: Option<wgpu::AdapterInfo>,
        }
        struct HostProbe(Arc<Mutex<Seen>>);
        impl Compositor<()> for HostProbe {
            fn render(&mut self, f: &mut Frame<'_, ()>) {
                let mut seen = self.0.lock().unwrap();
                seen.has_instance = f.instance().is_some();
                seen.adapter_info = f.adapter().map(wgpu::Adapter::get_info);
                seen.device_info = Some(f.device.adapter_info());
                f.restore_device_callbacks();
                f.draw_ui();
            }
        }
        // SAFETY: `CAMetalLayer` is a QuartzCore class whose `+new` returns a retained instance.
        let layer: Retained<AnyObject> = unsafe { msg_send![AnyClass::get(c"CAMetalLayer").expect("QuartzCore"), new] };
        let seen = Arc::new(Mutex::new(Seen::default()));
        let view = |_: &(), _: &mut Cx<()>| -> El { col().size(120.0, 80.0) };
        let spec = AppSpec::new("embed-host-probe", (120.0, 80.0), || (), view);
        // SAFETY: `layer` is a valid retained `CAMetalLayer` owned by this test and outlives `host`.
        let host = unsafe {
            LayerHost::from_core_animation_layer(
                Retained::as_ptr(&layer) as *mut std::ffi::c_void,
                &spec,
                (),
                (120.0, 80.0),
                2.0,
                true,
                Arc::new(|| {}),
            )
        };
        let Ok(mut host) = host else { return };
        host = host.with_compositor(HostProbe(Arc::clone(&seen)));
        let out = host.frame();
        assert!(out.drew);
        let seen = seen.lock().unwrap();
        assert!(seen.has_instance, "LayerHost Frame::instance must be Some");
        assert_eq!(
            seen.adapter_info,
            seen.device_info,
            "LayerHost Frame::adapter info must match Frame::device.adapter_info()",
        );
    }
}
