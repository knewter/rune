//! Embedded GPU surface host for native views that own their own window and frame loop:
//! `CAMetalLayer` on Apple, `ANativeWindow` on Android, and raw window handles (`HWND`, Xlib,
//! Xcb, or Wayland) on Windows, Linux, and the BSDs.

#![allow(unsafe_code)]

use std::sync::Arc;

use crate::compose::Compositor;
use crate::frame::compositor::{self, CompositorArgs};
use crate::frame::clock::FrameClock;
use crate::frame::host_step::{self, Acquire};
use crate::platform::embed_frame::{
    self, ConfigureOutcome, EmbedDamage, EmbedDamageTarget, EmbedSurface, EmbedSurfaceEvent, EmbedSurfaceHealth, FrameSummary,
    OwedConfiguration, SettleStep,
};
use crate::render::{Gpu, Renderer};
use crate::runtime::{AppDriver, Runtime, RuntimeCore, Waker};
use crate::time::Instant;
use crate::window::{Missed, Presented, PresentedSurface};

/// Pure, clock-injected display-link pacing and post-foreground watchdog state machines
/// (identical to [`crate::pacing`]).
pub use rune_present::pacing::ios as pacing;

/// The accessibility adapter Rune's own Android view answers TalkBack with, for a host with a
/// view of its own: its `AccessibilityNodeProvider` and `dispatchHoverEvent` call the
/// [`Adapter`](android_accessibility::Adapter)'s methods of those names, `sync_on_frame` runs
/// after each frame, and `node_semantics_json` says what a node carries beyond its
/// `AccessibilityNodeInfo` (a heading, a pane's title, custom actions, its place in a list).
#[cfg(all(target_os = "android", feature = "accessibility"))]
pub mod android_accessibility {
    pub use crate::a11y::android::focusable::NodeQuery;
    pub use crate::a11y::android::semantics::{PaneEvent, is_custom_action_id};
    pub use crate::a11y::android::{Adapter, SyncOutcome};
    pub use crate::machine::Attempt;
    pub use rune_a11y::android::{PlatformAction, QueuedEvents};
}

/// Warms the shared Android GPU device (without a surface) and compiles the default `Rgba8Unorm`
/// renderer on a background thread so the first Android page or embedded `LayerHost` avoids
/// cold pipeline-compile latency when its `ANativeWindow` arrives.
///
/// Safe and cheap to call multiple times (only the first call starts background work) and
/// panic-safe. `App::run` and `run_windows` call this automatically inside `nativeInit` (after
/// Android's cache directory is captured) unless skipped by `CpuFirst::Only` /
/// `RUNE_CPU_FIRST=only` or `App::with_gpu`.
#[cfg(target_os = "android")]
pub fn prewarm() {
    crate::platform::android::prewarm::start();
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

const _: fn() = || { fn assert_copy<T: Copy>() {} assert_copy::<EmbedFrame>(); };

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
    frame: rune_gpu::SurfaceTexture,
    target: rune_gpu::TextureView,
    encoder: rune_gpu::CommandEncoder,
    size: (u32, u32),
    format: rune_gpu::TextureFormat,
    capture: Option<crate::frame::capture::GpuCaptureBatch>,
}

struct AttachedSurface {
    surface: rune_gpu::Surface<'static>,
    /// What the surface is configured with, or is owed ([`LayerHostCore::configuration`]).
    config: rune_gpu::SurfaceConfiguration,
    /// A size the surface refused, or a lost GPU never took: Apple's recovery makes the surface
    /// again at it. Elsewhere a new size is owed on `config` instead.
    pending_resize_px: Option<(u32, u32)>,
    #[cfg(target_vendor = "apple")]
    copy_src: crate::window::MetalCopySrc,
    /// Non-owning `CAMetalLayer *` passed at attach time, valid until `detach_surface` or drop.
    #[cfg(target_vendor = "apple")]
    layer: *mut std::ffi::c_void,
}

/// Whether the GPU has finished what it was given, waiting at most
/// [`embed_frame::SETTLE_WAIT`].
fn gpu_idle(device: &rune_gpu::Device) -> bool {
    use rune_gpu::health::PollFailed;
    match rune_gpu::health::poll(device, rune_gpu::PollType::Wait { submission_index: None, timeout: Some(embed_frame::SETTLE_WAIT) }) {
        Ok(status) => status.is_queue_empty(),
        Err(PollFailed::Wait(rune_gpu::PollError::Timeout)) => false,
        // A lost device, or nothing this host can name to wait on; the configuration says what
        // is wrong.
        Err(_) => true,
    }
}

/// Whether a surface is owed its configuration, made at the head of the next frame once the GPU
/// has drained ([`OwedConfiguration`]), rather than configured where it is found stale. A Vulkan
/// or DX12 swapchain waits for the GPU's work on the old images; a `CAMetalLayer` only takes a
/// new drawable size, and its host recovers a lost GPU while configuring.
const OWES_CONFIGURATION: bool = !cfg!(target_vendor = "apple");

struct LayerHostCore {
    gpu: Arc<Gpu>,
    surface: Option<AttachedSurface>,
    renderer: Renderer,
    subtree_readbacks: crate::render::subtree_readback::SubtreeReadbackQueue,
    damage: EmbedDamage,
    clock: FrameClock,
    suspended: bool,
    post_present_redraw: bool,
    transparent: bool,
    wide_color: bool,
    wide_color_blend: crate::WideColorBlend,
    wide_color_depth: crate::WideColorDepth,
    frame_latency: Option<u32>,
    #[cfg_attr(not(any(target_os = "android", target_vendor = "apple")), allow(dead_code))] requested_features: rune_gpu::Features,
    #[cfg(any(target_os = "android", target_vendor = "apple"))] explicit_gpu: bool,
    surface_health: EmbedSurfaceHealth,
    #[cfg(target_os = "android")]
    has_presented: bool,
    #[cfg(target_os = "ios")]
    last_system_text_scale: f32,
    #[cfg(target_os = "ios")]
    last_system_hour_cycle: crate::HourCycle,
    #[cfg(target_vendor = "apple")]
    had_pending_captures: bool,
    /// The configuration the surface is owed: only [`LayerHostCore::settle_configuration`], at
    /// the head of a frame, makes it. A host's resize, an alpha change and an `Outdated` or
    /// `Lost` drawable owe it rather than configuring with the frame's work still on the GPU.
    configuration: OwedConfiguration,
    /// The `ANativeWindow *` the surface was made from (0 for none), so a surface the GPU keeps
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
    #[allow(clippy::too_many_arguments)]
    fn configure_embed_surface(
        gpu: &Gpu,
        surface: &rune_gpu::Surface<'static>,
        viewport: (f32, f32),
        scale: f32,
        requested_srgb_blend: bool,
        wide_color: bool,
        wide_color_blend: crate::WideColorBlend,
        wide_color_depth: crate::WideColorDepth,
        transparent: bool,
        frame_latency: Option<u32>,
        unsupported_msg: &'static str,
    ) -> Result<(rune_gpu::SurfaceConfiguration, embed_frame::EmbedViewport, bool), EmbedError> {
        let vp = embed_frame::sanitize_embed_viewport(viewport, scale, gpu.device.limits().max_texture_dimension_2d);
        let resolved_latency = crate::window::frame_latency(frame_latency);
        let (mut config, _) = crate::window::surface_config_with_latency(
            surface, &gpu.adapter, vp.px, requested_srgb_blend, false, wide_color, wide_color_blend, true, resolved_latency,
        )
        .ok_or_else(|| EmbedError::Surface(unsupported_msg.to_owned()))?;
        #[cfg(target_vendor = "apple")]
        {
            let caps = surface.get_capabilities(&gpu.adapter);
            config.alpha_mode = select_embed_alpha_mode(transparent, &caps.alpha_modes)?;
        }
        #[cfg(not(target_vendor = "apple"))]
        if transparent {
            let caps = surface.get_capabilities(&gpu.adapter);
            config.alpha_mode = select_embed_alpha_mode(true, &caps.alpha_modes)?;
        }
        crate::window::apply_wide_color_depth(surface, wide_color_depth);
        crate::window::configure(surface, gpu, &config).map_err(EmbedError::Surface)?;
        let srgb_blend = crate::window::effective_srgb_blend_for_config(&config, requested_srgb_blend);
        Ok((config, vp, srgb_blend))
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_from_configured(
        gpu: Arc<Gpu>,
        surface: rune_gpu::Surface<'static>,
        #[cfg(target_vendor = "apple")] layer: *mut std::ffi::c_void,
        config: rune_gpu::SurfaceConfiguration,
        vp: embed_frame::EmbedViewport,
        srgb_blend: bool,
        wide_color: bool,
        wide_color_blend: crate::WideColorBlend,
        wide_color_depth: crate::WideColorDepth,
        transparent: bool,
        frame_latency: Option<u32>,
        requested_features: rune_gpu::Features,
    ) -> Result<(Box<Self>, (f32, f32), f32, Instant), EmbedError> {
        let target_format = crate::window::blend_target(config.format, srgb_blend);
        #[cfg(target_os = "android")]
        let mut renderer = match crate::platform::android::prewarm::take_renderer(&gpu, target_format) {
            Some(prewarmed) => prewarmed,
            None => Renderer::try_new(&gpu.device, target_format).map_err(EmbedError::Surface)?,
        };
        #[cfg(not(target_os = "android"))]
        let mut renderer = Renderer::try_new(&gpu.device, target_format).map_err(EmbedError::Surface)?;
        renderer.attach_gpu(&gpu);
        renderer.set_srgb_blend(srgb_blend);
        let now = crate::time::now();
        let core = Box::new(Self {
            gpu,
            surface: Some(AttachedSurface { surface, config, pending_resize_px: None, #[cfg(target_vendor = "apple")] copy_src: Default::default(), #[cfg(target_vendor = "apple")] layer }),
            renderer,
            subtree_readbacks: Default::default(),
            damage: EmbedDamage::default(),
            clock: FrameClock::new(now),
            suspended: vp.suspended,
            post_present_redraw: false,
            transparent,
            wide_color,
            wide_color_blend,
            wide_color_depth,
            frame_latency,
            requested_features,
            #[cfg(any(target_os = "android", target_vendor = "apple"))] explicit_gpu: false,
            surface_health: EmbedSurfaceHealth::default(),
            #[cfg(target_os = "android")]
            has_presented: false,
            #[cfg(target_os = "ios")]
            last_system_text_scale: crate::platform::text_scale::DEFAULT,
            #[cfg(target_os = "ios")]
            last_system_hour_cycle: crate::HourCycle::H24,
            #[cfg(target_vendor = "apple")]
            had_pending_captures: false,
            configuration: OwedConfiguration::default(),
            #[cfg(target_os = "android")]
            window: 0,
            viewport: vp.logical,
            scale: vp.scale,
            #[cfg(target_os = "android")]
            translucent: false,
            presented: None,
        });
        Ok((core, vp.logical, vp.scale, now))
    }

    #[cfg(not(target_os = "android"))]
    #[allow(clippy::too_many_arguments)]
    fn from_gpu_and_surface(
        gpu: Arc<Gpu>,
        surface: rune_gpu::Surface<'static>,
        #[cfg(target_vendor = "apple")] layer: *mut std::ffi::c_void,
        viewport: (f32, f32),
        scale: f32,
        wide_color: bool,
        wide_color_blend: crate::WideColorBlend,
        wide_color_depth: crate::WideColorDepth,
        transparent: bool,
        frame_latency: Option<u32>,
        requested_features: rune_gpu::Features,
    ) -> Result<(Box<Self>, (f32, f32), f32, Instant), EmbedError> {
        let (config, vp, srgb_blend) = Self::configure_embed_surface(
            &gpu,
            &surface,
            viewport,
            scale,
            true,
            wide_color,
            wide_color_blend,
            wide_color_depth,
            transparent,
            frame_latency,
            "embedded native surface has no supported wgpu surface configuration",
        )?;
        Self::finish_from_configured(
            gpu, surface, #[cfg(target_vendor = "apple")] layer, config, vp, srgb_blend, wide_color, wide_color_blend, wide_color_depth, transparent, frame_latency, requested_features,
        )
    }

    /// Readies `rt` for this host. Its blend mode is the runtime's own (sRGB unless the app asked
    /// for `App::srgb_blend(false)`): a surface made for sRGB blending is reconfigured for linear
    /// here, before the first frame, rather than the runtime being switched to match it.
    fn configure_runtime(&mut self, rt: &mut RuntimeCore, now: Instant) {
        rt.set_os_drag(false);
        rt.set_pointer_lock_supported(false);
        rt.set_subtree_capture_hosted(true);
        rt.set_outline_gliding(self.gpu.outline_gliding());
        rt.set_transparent(self.transparent);
        if self.transparent {
            rt.set_subpixel_order(crate::text::SubpixelOrder::Flat);
        }
        rt.wall_start = Some(now);
        rt.frame.set_record_events(false);
        let Some(attached) = &self.surface else { return };
        if crate::window::is_wide_color_config(&attached.config)
            && (self.wide_color_blend == crate::WideColorBlend::Linear
                || attached.config.color_space == rune_gpu::SurfaceColorSpace::ExtendedSrgbLinear)
        {
            rt.set_srgb_blend(false);
        }
        if rt.srgb_blend() == self.renderer.srgb_blend() {
            let target_format = crate::window::blend_target(attached.config.format, rt.srgb_blend());
            crate::window::rebuild_renderer_core(&self.gpu.device, &mut self.renderer, target_format, rt);
        } else if !self.reblend(rt, &mut || {}) {
            let msg = "embedded layer surface could not follow the runtime's blend mode";
            rune_core::eprintln_lossy!("rune: {msg}");
            rune_core::diagnostic::emit(rune_core::diagnostic::DiagnosticSubsystem::Surface, rune_core::diagnostic::DiagnosticSeverity::Degraded, rune_core::diagnostic::DiagnosticCode::SurfaceFeatureFallback, rt.window_key(), msg);
        }
    }

    fn detach_surface(&mut self) {
        self.presented = None;
        self.surface = None;
        self.suspended = true;
        self.post_present_redraw = false;
        self.damage.reset();
        self.wide_color_depth = crate::WideColorDepth::Float16;
        self.configuration = OwedConfiguration::default();
        #[cfg(target_os = "android")]
        {
            self.window = 0;
        }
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
            .then(|| {
                [rune_gpu::CompositeAlphaMode::PreMultiplied, rune_gpu::CompositeAlphaMode::Inherit]
                    .into_iter()
                    .find(|mode| caps.alpha_modes.contains(mode))
            })
            .flatten();
        let resting = select_embed_alpha_mode(self.transparent, &caps.alpha_modes).unwrap_or(attached.config.alpha_mode);
        let mode = wanted.unwrap_or(resting);
        if attached.config.alpha_mode != mode {
            attached.config.alpha_mode = mode;
            self.configuration.owe();
            self.presented = None;
            self.damage.reset();
        }
        let translucent = wanted.is_some() || self.transparent;
        rt.set_transparent(translucent);
        if translucent {
            rt.set_subpixel_order(crate::text::SubpixelOrder::Flat);
        }
        rt.invalidate();
        wanted.is_some()
    }

    /// Whether the surface is owed a configuration the next frame makes.
    fn reconfigure_owed(&self) -> bool {
        self.surface.is_some() && self.configuration.is_owed()
    }

    /// Makes an owed configuration ([`OwedConfiguration`]) at the head of a frame, after letting
    /// the GPU drain, without a panic. Returns whether the frame may acquire and draw:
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
        self.damage.reset();
        let taken = match crate::window::configure(&attached.surface, &self.gpu, &attached.config) {
            Ok(()) => true,
            Err(error) => {
                let msg = format!("embedded layer surface was not configured, and is tried again: {error}");
                eprintln!("rune: {msg}");
                rune_core::diagnostic::emit(rune_core::diagnostic::DiagnosticSubsystem::Surface, rune_core::diagnostic::DiagnosticSeverity::Degraded, rune_core::diagnostic::DiagnosticCode::SurfaceConfigureFailed, None, &msg);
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
    /// owing it: for a surface the driver keeps refusing, or one it reports lost. A surface that
    /// cannot be made again is dropped, and frames draw nothing until the host's next window.
    #[cfg(target_os = "android")]
    fn remake_surface(&mut self) {
        let Some(old) = self.surface.take() else { return };
        self.presented = None;
        self.damage.reset();
        let config = old.config;
        // The old swapchain goes before a new one is made on the same window.
        drop(old.surface);
        // SAFETY: `self.window` is the `ANativeWindow*` the host attached and holds until it
        // detaches the surface, which clears it; `create_android_surface` refuses null.
        match unsafe { create_android_surface(&self.gpu.instance, self.window as *mut std::ffi::c_void) } {
            Ok(surface) => {
                eprintln!("rune: the surface kept refusing its configuration and was made again");
                self.surface = Some(AttachedSurface { surface, config, pending_resize_px: None });
                self.configuration.owe();
            }
            Err(error) => {
                eprintln!("rune: the surface could not be made again: {error}");
                self.configuration = OwedConfiguration::default();
            }
        }
    }

    #[cfg(not(target_os = "android"))]
    #[allow(clippy::too_many_arguments)]
    fn attach_surface(
        &mut self,
        rt: &mut RuntimeCore,
        surface: rune_gpu::Surface<'static>,
        #[cfg(target_vendor = "apple")] layer: *mut std::ffi::c_void,
        viewport: (f32, f32),
        scale: f32,
        unsupported_msg: &'static str,
    ) -> Result<(), String> {
        let srgb_blend = rt.srgb_blend();
        let wide_color_depth = rt.wide_color_depth();
        let (config, vp, effective_srgb_blend) = Self::configure_embed_surface(
            &self.gpu,
            &surface,
            viewport,
            scale,
            srgb_blend,
            self.wide_color,
            self.wide_color_blend,
            wide_color_depth,
            self.transparent,
            self.frame_latency,
            unsupported_msg,
        )
        .map_err(String::from)?;
        if effective_srgb_blend != srgb_blend { rt.set_srgb_blend(effective_srgb_blend); }
        rt.set_transparent(self.transparent);
        if self.transparent {
            rt.set_subpixel_order(crate::text::SubpixelOrder::Flat);
        }
        let target_format = crate::window::blend_target(config.format, effective_srgb_blend);
        crate::window::rebuild_renderer_core(&self.gpu.device, &mut self.renderer, target_format, rt);
        self.wide_color_depth = wide_color_depth;
        self.presented = None;
        self.surface = Some(AttachedSurface { surface, config, pending_resize_px: None, #[cfg(target_vendor = "apple")] copy_src: Default::default(), #[cfg(target_vendor = "apple")] layer });
        self.configuration = OwedConfiguration::default();
        self.damage.reset();
        self.surface_health.step(EmbedSurfaceEvent::Resized);
        self.suspended = vp.suspended;
        (self.viewport, self.scale) = (vp.logical, vp.scale);
        rt.set_viewport(vp.logical, vp.scale);
        Ok(())
    }

    fn emit_configure_failed(rt: &RuntimeCore, msg: &str) {
        rune_core::eprintln_lossy!("rune: {msg}");
        rune_core::diagnostic::emit(rune_core::diagnostic::DiagnosticSubsystem::Surface, rune_core::diagnostic::DiagnosticSeverity::Error, rune_core::diagnostic::DiagnosticCode::SurfaceConfigureFailed, rt.window_key(), msg);
    }

    fn recover_if_lost(
        &mut self,
        #[cfg_attr(not(target_vendor = "apple"), allow(unused_variables))] rt: &mut RuntimeCore,
        #[cfg_attr(not(target_vendor = "apple"), allow(unused_variables))] target_px: Option<(u32, u32)>,
        #[cfg_attr(not(target_vendor = "apple"), allow(unused_variables))] context: &str,
        #[cfg_attr(not(target_vendor = "apple"), allow(unused_variables))] on_release_gpu: &mut dyn FnMut(),
    ) -> Option<bool> {
        #[cfg(target_vendor = "apple")]
        { (self.gpu.is_lost() && self.surface.is_some()).then(|| self.try_recover_lost_gpu(rt, target_px, context, on_release_gpu)) }
        #[cfg(not(target_vendor = "apple"))]
        { None }
    }

    fn resize(&mut self, rt: &mut RuntimeCore, viewport: (f32, f32), scale: f32, on_release_gpu: &mut dyn FnMut()) {
        let vp = embed_frame::sanitize_embed_viewport(viewport, scale, self.gpu.device.limits().max_texture_dimension_2d);
        if vp.suspended { self.suspended = true; self.damage.reset(); return; }
        let ((px_w, px_h), scale) = (vp.px, vp.scale);
        let mut reset = rt.env.scale.to_bits() != scale.to_bits();
        if self.surface.is_some() {
            self.suspended = false;
            self.surface_health.step(EmbedSurfaceEvent::Resized);
            if let Some(ok) = self.recover_if_lost(rt, Some((px_w, px_h)), "before resize", on_release_gpu) {
                if !ok {
                    if let Some(a) = &mut self.surface { a.pending_resize_px = Some((px_w, px_h)); }
                    self.damage.reset();
                }
                self.presented = None;
                (self.viewport, self.scale) = ((px_w as f32 / scale, px_h as f32 / scale), scale);
                rt.set_viewport(self.viewport, scale);
                return;
            }
            let next_cfg = self.surface.as_mut().and_then(|a| if a.config.width != px_w || a.config.height != px_h {
                let mut cfg = a.config.clone(); (cfg.width, cfg.height) = (px_w, px_h); Some(cfg)
            } else { a.pending_resize_px = None; None });
            if let Some(next_cfg) = next_cfg {
                reset = true;
                self.presented = None;
                if OWES_CONFIGURATION {
                    // Owed, not made: the next frame configures it before it draws (a frame drawn
                    // at the old size would be presented stretched), so Android's
                    // `surfaceChanged` never waits on the GPU, and the several sizes of a
                    // rotation configure once.
                    if let Some(a) = &mut self.surface { a.config = next_cfg; }
                    self.configuration.owe();
                } else {
                    let res = crate::window::configure(&self.surface.as_ref().expect("surface").surface, &self.gpu, &next_cfg);
                    match res {
                        Ok(()) => if let Some(a) = &mut self.surface { a.config = next_cfg; a.pending_resize_px = None; },
                        Err(error) => match self.recover_if_lost(rt, Some((px_w, px_h)), "during resize", on_release_gpu) {
                            Some(true) => {}
                            rec => {
                                if let Some(a) = &mut self.surface { a.pending_resize_px = Some((px_w, px_h)); }
                                if rec.is_none() { Self::emit_configure_failed(rt, &format!("embedded layer surface refused its new size: {error}")); }
                            }
                        },
                    }
                }
            }
        }
        if reset { self.damage.reset(); }
        (self.viewport, self.scale) = ((px_w as f32 / scale, px_h as f32 / scale), scale);
        rt.set_viewport(self.viewport, scale);
    }

    /// Acquires the next drawable. Off Apple ([`OWES_CONFIGURATION`]), `Outdated` owes the
    /// surface its configuration, which the next frame makes after the GPU drains, rather than
    /// configuring here with the frame's work just submitted, and `Lost` makes the surface again
    /// from its window on Android; either is an `Outdated` miss to [`EmbedSurfaceHealth`], which
    /// asks for the next frame. On Apple it reconfigures and retries once, recovering a lost
    /// shared Metal GPU.
    fn acquire(&mut self, rt: &mut RuntimeCore, on_release_gpu: &mut dyn FnMut()) -> Acquire<rune_gpu::SurfaceTexture> {
        let Some(attached) = &self.surface else { return Acquire::Missed(Missed::Unconfigured); };
        if attached.config.width == 0 || attached.config.height == 0 { return Acquire::Missed(Missed::Occluded); }
        if self.recover_if_lost(rt, None, "before acquire", on_release_gpu) == Some(false) { return Acquire::Missed(Missed::Unconfigured); }
        let _acquire = crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::Acquire);
        let mut retries = 1u8;
        loop {
            let current = self.surface.as_ref().expect("surface").surface.get_current_texture();
            match current {
                rune_gpu::CurrentSurfaceTexture::Success(f) | rune_gpu::CurrentSurfaceTexture::Suboptimal(f) => return Acquire::Ready(f),
                rune_gpu::CurrentSurfaceTexture::Outdated if OWES_CONFIGURATION => {
                    self.damage.reset();
                    self.presented = None;
                    self.configuration.owe();
                    return Acquire::Missed(Missed::Outdated);
                }
                rune_gpu::CurrentSurfaceTexture::Lost if OWES_CONFIGURATION => {
                    self.damage.reset();
                    self.presented = None;
                    #[cfg(target_os = "android")]
                    self.remake_surface();
                    #[cfg(not(target_os = "android"))]
                    self.configuration.owe();
                    return Acquire::Missed(Missed::Outdated);
                }
                rune_gpu::CurrentSurfaceTexture::Outdated | rune_gpu::CurrentSurfaceTexture::Lost => {
                    self.damage.reset();
                    self.presented = None;
                    let configured = match self.recover_if_lost(rt, None, "during acquire", on_release_gpu) {
                        Some(ok) => ok,
                        None => {
                            let candidate = self.surface.as_ref().expect("surface").pending_resize_px.map(|(w, h)| {
                                let mut cfg = self.surface.as_ref().expect("surface").config.clone(); (cfg.width, cfg.height) = (w, h); cfg
                            });
                            let res = {
                                let a = self.surface.as_ref().expect("surface");
                                crate::window::configure(&a.surface, &self.gpu, candidate.as_ref().unwrap_or(&a.config))
                            };
                            match res {
                                Ok(()) => { if let (Some(cfg), Some(a)) = (candidate, &mut self.surface) { a.config = cfg; a.pending_resize_px = None; } true }
                                Err(error) => self.recover_if_lost(rt, None, "during acquire", on_release_gpu).unwrap_or_else(|| {
                                    Self::emit_configure_failed(rt, &format!("embedded layer surface refused reconfiguration: {error}"));
                                    false
                                }),
                            }
                        }
                    };
                    if !configured { return Acquire::Missed(Missed::Unconfigured); }
                    if retries == 0 { return Acquire::Missed(Missed::Outdated); }
                    retries -= 1;
                }
                _ => {
                    if retries > 0 && let Some(ok) = self.recover_if_lost(rt, None, "after acquire failure", on_release_gpu) {
                        if !ok { return Acquire::Missed(Missed::Unconfigured); }
                        retries -= 1;
                        continue;
                    }
                    return Acquire::Missed(Missed::Timeout);
                }
            }
        }
    }

    fn reblend(&mut self, rt: &mut RuntimeCore, on_release_gpu: &mut dyn FnMut()) -> bool {
        if let Some(ok) = self.recover_if_lost(rt, None, "before reblend", on_release_gpu) { return ok; }
        let ok = {
            let Some(attached) = &mut self.surface else { return false };
            let mut alpha = None;
            let ok = crate::window::reblend_core(&attached.surface, &self.gpu, &mut attached.config, &mut self.renderer, &mut alpha, rt, &mut self.wide_color_depth, None);
            if ok && crate::window::is_wide_color_config(&attached.config) { self.wide_color_blend = if rt.srgb_blend() { crate::WideColorBlend::Srgb } else { crate::WideColorBlend::Linear }; }
            ok
        };
        if ok { self.damage.reset(); self.presented = None; return true; }
        self.recover_if_lost(rt, None, "during reblend", on_release_gpu).unwrap_or(false)
    }

    fn prepare_draw(&mut self, rt: &mut RuntimeCore, frame: rune_gpu::SurfaceTexture, has_compositor: bool) -> PreparedEmbedFrame {
        let attached = self.surface.as_ref().expect("surface attached when drawable was acquired");
        let target_format = crate::window::blend_target(attached.config.format, rt.srgb_blend());
        let view_format = (target_format != attached.config.format).then_some(target_format);
        // One view per swapchain image keeps its framebuffers across frames. A new view each frame
        // makes them again, and a PowerVR driver allocates and frees a render target's memory with
        // every framebuffer.
        #[cfg(all(any(target_os = "linux", target_os = "android"), not(feature = "test-gpu-noop")))]
        let target = frame.cached_view(view_format);
        #[cfg(not(all(any(target_os = "linux", target_os = "android"), not(feature = "test-gpu-noop"))))]
        let target = frame.texture.create_view(&rune_gpu::TextureViewDescriptor { format: view_format, ..Default::default() });
        let size = (attached.config.width, attached.config.height);
        let dmg_target = EmbedDamageTarget::for_surface(&attached.surface, &attached.config, has_compositor, false);
        self.damage.prepare(&mut self.renderer, &self.gpu, rt, dmg_target);
        let encoder = self.gpu.device.create_command_encoder(&Default::default());
        PreparedEmbedFrame { frame, target, encoder, size, format: target_format, capture: None }
    }

    fn draw_default(&mut self, rt: &mut RuntimeCore, prepared: &mut PreparedEmbedFrame) {
        let clear = rt.clear_color_for([prepared.size.0 as f32, prepared.size.1 as f32]);
        host_step::draw_ui(&mut self.renderer, &self.gpu, &mut prepared.encoder, &prepared.target, rt, prepared.size, clear);
    }

    fn submit_and_present(
        &mut self,
        rt: &mut RuntimeCore,
        #[cfg_attr(not(any(target_os = "windows", target_os = "linux", target_os = "android")), allow(unused_mut))] mut prepared: PreparedEmbedFrame,
        capture_sink: crate::frame::capture::ReplySink,
        on_release_gpu: &mut dyn FnMut(),
    ) -> Instant {
        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "android"))]
        self.gpu.transition_for_present(&mut prepared.encoder, &prepared.frame.texture);
        self.renderer.submit(&self.gpu.queue, prepared.encoder);
        if let Some(batch) = prepared.capture {
            batch.spawn_native(Arc::clone(&self.gpu), capture_sink);
        }
        self.gpu.queue.present(prepared.frame);
        crate::render::gpu_events::presented();
        if !self.gpu.is_lost() {
            #[cfg(target_os = "android")]
            { self.has_presented = true; }
            self.renderer.warm_effects(&self.gpu.device);
            #[cfg(target_os = "android")]
            crate::render::flush_pipeline_cache_async(&self.gpu.device);
        } else if self.recover_if_lost(rt, None, "after present", on_release_gpu) == Some(true) {
            rt.invalidate();
            self.post_present_redraw = true;
        }
        crate::time::now()
    }
}

/// What a [`LayerHost`] draws with: the GPU, always, except on Android where the CPU renderer
/// stands in for a GPU that never came or was lost and could not be made again.
#[cfg(not(all(target_os = "android", feature = "cpu-boot")))]
type LayerCore = Box<LayerHostCore>;
#[cfg(all(target_os = "android", feature = "cpu-boot"))]
use android::cpu::LayerCore;

/// Drives one Rune [`Runtime`] and [`Renderer`] directly onto an embedded native surface
/// (`CAMetalLayer` on Apple, `ANativeWindow` on Android, raw window handle on Windows/Linux/BSD).
///
/// Pause frame ticks while the host app is backgrounded or after [`Self::detach_surface`]:
/// Metal forbids drawable acquisition after `didEnterBackground`, and Android destroys the
/// underlying `ANativeWindow` across `surfaceDestroyed` / `surfaceCreated`.
pub struct LayerHost<S: 'static> {
    core: LayerCore,
    compositor: Option<Box<dyn Compositor<S>>>,
    clipboard: Option<crate::clipboard::Client>,
    frame_capture: crate::frame::capture::CaptureClient,
    observability: embed_frame::EmbedObservability,
    wake: Waker,
    rt: Box<Runtime<S>>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<LayerHost<[u8; 65_536]>>() <= 256);

impl<S: 'static> LayerHost<S> {
    /// Whether frames keep their alpha, for a window Android shows over another app (a sheet
    /// over a scrim): the swapchain composites what is under the pixels Rune leaves clear, and
    /// the runtime clears to nothing. The window's own `Surface` must already be translucent
    /// (`PixelFormat.TRANSLUCENT`). Returns whether the surface composites alpha; where it
    /// can't, or while no surface is attached, frames stay opaque. A later surface keeps it.
    #[cfg(target_os = "android")]
    pub fn set_translucent(&mut self, on: bool) -> bool {
        #[cfg(feature = "cpu-boot")]
        if let LayerCore::Cpu(cpu) = &mut self.core {
            return cpu.set_translucent(self.rt.core_mut(), on);
        }
        self.core.set_translucent(self.rt.core_mut(), on)
    }

    /// The system bars, display cutout and soft keyboard over the view, in points (top, right,
    /// bottom, left), as [`Cx::safe_area`](crate::Cx::safe_area) reports them
    /// ([`Runtime::set_safe_area`]). The view runs again when they change.
    pub fn set_safe_area(&mut self, insets: [f32; 4]) {
        self.rt.set_safe_area(insets);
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
        #[cfg(all(target_os = "android", feature = "cpu-boot"))]
        if let LayerCore::Cpu(_) = &self.core {
            // No compositor moves here: its effects are drawn by their fallbacks, at rest.
            return self.rt.core().wants_frame();
        }
        (self.visible() && self.compositor.as_ref().is_some_and(|c| c.animating()))
            || self.core.reconfigure_owed()
            || self.rt.core().wants_frame()
    }

    /// Whether frames can be shown: a surface is attached and the host is not suspended.
    pub fn visible(&self) -> bool {
        #[cfg(all(target_os = "android", feature = "cpu-boot"))]
        if let LayerCore::Cpu(cpu) = &self.core {
            return cpu.visible();
        }
        self.core.surface.is_some() && !self.core.suspended
    }

    /// The host needs the next frame drawn and presented whatever it draws (Android's
    /// `surfaceRedrawNeeded`): the frame the surface last showed is forgotten, so a quiet frame
    /// does not stand in for it.
    pub fn redraw_needed(&mut self) {
        #[cfg(all(target_os = "android", feature = "cpu-boot"))]
        if let LayerCore::Cpu(cpu) = &mut self.core {
            return cpu.redraw_needed();
        }
        self.core.presented = None;
    }

    /// Detaches and drops the active GPU swapchain surface while keeping the Rune [`Runtime`],
    /// app state, GPU device, and renderer alive. Call this before the host destroys its native
    /// surface (for example, inside Android's `surfaceDestroyed` before `ANativeWindow_release`).
    pub fn detach_surface(&mut self) {
        #[cfg(all(target_os = "android", feature = "cpu-boot"))]
        if let LayerCore::Cpu(cpu) = &mut self.core {
            return cpu.detach_surface();
        }
        self.core.detach_surface();
    }

    /// Whether a native GPU surface is currently attached.
    pub fn has_surface(&self) -> bool {
        #[cfg(all(target_os = "android", feature = "cpu-boot"))]
        if let LayerCore::Cpu(cpu) = &self.core {
            return cpu.has_surface();
        }
        self.core.surface.is_some()
    }

    /// Whether this host was configured for a transparent swapchain surface.
    pub fn is_transparent(&self) -> bool {
        #[cfg(all(target_os = "android", feature = "cpu-boot"))]
        if let LayerCore::Cpu(cpu) = &self.core {
            return cpu.is_transparent();
        }
        self.core.transparent
    }

    /// Attaches a custom [`Compositor`] (e.g. for [`El::effect`](crate::El::effect) shader passes)
    /// and turns on `Runtime::track_marks` so `rt.marks` aligns with `rt.instances`.
    pub fn with_compositor(mut self, compositor: impl Compositor<S>) -> Self {
        self.set_boxed_compositor(Box::new(compositor));
        self
    }

    pub(crate) fn set_boxed_compositor(&mut self, compositor: Box<dyn Compositor<S>>) {
        crate::gpu::register_wgsl_compiler();
        self.rt.track_marks = true;
        #[cfg(all(target_os = "android", feature = "cpu-boot"))]
        self.core.request_features(compositor.features());
        #[cfg(not(all(target_os = "android", feature = "cpu-boot")))]
        {
            self.core.requested_features |= compositor.features();
        }
        self.compositor = Some(compositor);
    }

    pub(crate) fn set_observability(
        &mut self,
        obs: crate::frame::stage::WindowObservability,
        window: Option<&str>,
    ) {
        self.observability.set(obs, window);
    }

    pub(crate) fn enable_system_clipboard(&mut self) {
        let mut client = crate::clipboard::Client::default();
        client.connect(self.wake.clone());
        self.clipboard = Some(client);
    }

    /// Connects this embedded host to the OS clipboard (`NSPasteboard` on macOS, `UIPasteboard`
    /// on iOS, `ClipboardManager` on Android) using the waker passed at construction, matching
    /// `rune::run`.
    ///
    /// Receives asynchronous clipboard replies before each [`Self::frame`] step and flushes
    /// copy/paste/read requests after stepping. Runtimes with a test
    /// [`MemoryClipboard`](crate::clipboard::MemoryClipboard) installed continue to route through
    /// that memory clipboard.
    pub fn with_system_clipboard(mut self) -> Self {
        self.enable_system_clipboard();
        self
    }

    #[cfg_attr(not(target_os = "ios"), allow(dead_code))]
    pub(crate) fn receive_clipboard(&mut self) -> bool {
        self.clipboard
            .as_ref()
            .is_some_and(|cb| cb.receive_core(self.rt.core_mut()))
    }

    #[cfg_attr(not(target_os = "ios"), allow(dead_code))]
    pub(crate) fn flush_clipboard(&mut self) {
        if let Some(cb) = &self.clipboard {
            cb.flush_core(self.rt.core_mut());
        }
    }

    #[cfg_attr(not(target_os = "ios"), allow(dead_code))]
    pub(crate) fn receive_frame_captures(&mut self) -> bool {
        self.frame_capture.receive_core(self.rt.core_mut())
    }

    pub fn runtime(&self) -> &Runtime<S> {
        &self.rt
    }

    /// The adapter this layer draws on: its name, backend and driver, for a host's log. `None`
    /// while the CPU renderer draws ([`cpu_fallback`](Self::cpu_fallback)).
    pub fn adapter_info(&self) -> Option<rune_gpu::AdapterInfo> {
        #[cfg(all(target_os = "android", feature = "cpu-boot"))]
        if let LayerCore::Cpu(_) = &self.core {
            return None;
        }
        Some(self.core.gpu.adapter.get_info())
    }

    /// Why the CPU renderer draws this layer, or `None` while the GPU does.
    pub fn cpu_fallback(&self) -> Option<&str> {
        #[cfg(all(target_os = "android", feature = "cpu-boot"))]
        if let LayerCore::Cpu(cpu) = &self.core {
            return Some(cpu.reason());
        }
        None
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
        #[cfg(all(target_os = "android", feature = "cpu-boot"))]
        if let LayerCore::Cpu(cpu) = &mut self.core {
            return cpu.resize(self.rt.core_mut(), viewport, scale);
        }
        let comp = &mut self.compositor;
        self.core.resize(self.rt.core_mut(), viewport, scale, &mut || if let Some(c) = comp.as_mut() { c.release_gpu(); });
    }

    /// Releases cached glyph layouts, dormant scene slots, spare buffers, image atlas pages
    /// (when `all` is true), and GPU scratch/staging allocations.
    ///
    /// Safe to call while backgrounded or in response to an OS memory warning
    /// (`UIApplicationDidReceiveMemoryWarningNotification` on iOS). Never acquires a swapchain
    /// drawable or blocks on the GPU.
    pub fn trim_memory(&mut self, all: bool) {
        let comp_dropped = self
            .compositor
            .as_mut()
            .is_some_and(|c| c.trim_caches(crate::compose::CacheTrim::Rest { all }));
        let rt = self.rt.core_mut();
        if all {
            rt.drop_images();
            if !rt.live_visible() {
                rt.drop_hidden_masks();
            }
        }
        rt.rest();
        #[cfg(all(target_os = "android", feature = "cpu-boot"))]
        if let LayerCore::Cpu(cpu) = &mut self.core {
            return cpu.trim_memory(all);
        }
        self.core.renderer.core.sync_outline_used_rows(rt.text.atlas.outlines.rows());
        let released_damage = self.core.renderer.give_back_runtime(rt, all);
        if all {
            self.core.damage.reset();
            rune_gpu::health::poll(&self.core.gpu.device, rune_gpu::PollType::Poll).ok();
            self.core.renderer.trim_uploads();
        } else if released_damage || comp_dropped {
            rune_gpu::health::poll(&self.core.gpu.device, rune_gpu::PollType::Poll).ok();
        }
    }

    fn frame_inner(&mut self, target: Option<Instant>) -> FrameSummary {
        #[cfg(target_os = "ios")]
        {
            let cached = crate::platform::text_scale::cached();
            if cached.to_bits() != self.core.last_system_text_scale.to_bits() {
                self.core.last_system_text_scale = cached;
                self.rt.set_system_text_scale(cached);
            }
            let hc = crate::platform::hour_cycle::cached();
            if hc != self.core.last_system_hour_cycle {
                self.core.last_system_hour_cycle = hc;
                self.rt.core_mut().sync_os_hour_cycle(hc);
            }
        }
        _ = self.receive_clipboard();
        _ = self.receive_frame_captures();
        // An owed configuration (a new size, an alpha change, an `Outdated` drawable, a refusal)
        // is made before anything is drawn into the surface, once the GPU has drained; until
        // then the frame draws nothing and asks for the next.
        #[cfg(all(target_os = "android", feature = "cpu-boot"))]
        if let Some(out) = self.frame_without_gpu(target) {
            self.flush_clipboard();
            return out;
        }
        if !self.core.suspended && !self.core.settle_configuration() {
            self.flush_clipboard();
            return FrameSummary { animating: true, ..FrameSummary::default() };
        }
        { let c = &mut *self.core; _ = embed_frame::subtree::poll(self.rt.core_mut(), &mut c.subtree_readbacks, Some(&c.gpu)); }
        let obs = self.observability.begin(self.suspended());
        let mut out = embed_frame::run_embed_frame_in_scope(self, target);
        self.observability.finish(obs, &out, target, self.rt.core());
        { let can_submit = !self.suspended(); let c = &mut *self.core; embed_frame::subtree::after_frame(self.rt.core_mut(), &mut c.subtree_readbacks, &c.gpu, &mut c.renderer, &self.wake, can_submit, &mut out.animating); }
        self.flush_clipboard();
        out
    }

    /// Steps animations and layout to `Instant::now()` and presents one frame, following the
    /// shared `frame::host_step` order. Returns `drew: false` when suspended or detached.
    pub fn frame(&mut self) -> EmbedFrame { self.frame_inner(None).into() }

    /// Steps animations to display-link target `at` (`CADisplayLink.targetTimestamp`) and presents.
    pub fn frame_at(&mut self, at: Instant) -> EmbedFrame { self.frame_inner(Some(at)).into() }

}

impl<S: 'static> EmbedSurface for LayerHost<S> {
    type Drawable = rune_gpu::SurfaceTexture;
    type Prepared = PreparedEmbedFrame;

    fn suspended(&self) -> bool {
        self.core.suspended
            || self.core.surface.as_ref().is_none_or(|a| a.config.width == 0 || a.config.height == 0)
    }
    #[cfg(target_vendor = "apple")]
    fn steps_before_acquire(&self) -> bool {
        self.core.gpu.backend() == rune_gpu::Backend::Metal && !self.core.gpu.is_lost()
    }
    fn surface_health_mut(&mut self) -> &mut EmbedSurfaceHealth { &mut self.core.surface_health }
    fn renderer_srgb_blend(&self) -> bool { self.core.renderer.srgb_blend() }
    fn rt_srgb_blend(&self) -> bool { self.rt.core().srgb_blend() }
    fn needs_depth_reblend(&self) -> bool {
        self.core.wide_color_depth != self.rt.core().wide_color_depth()
            && self.core.surface.as_ref().is_some_and(|a| crate::window::is_wide_color_config(&a.config))
    }
    fn reblend(&mut self) -> bool {
        let comp = &mut self.compositor;
        self.core.reblend(self.rt.core_mut(), &mut || if let Some(c) = comp.as_mut() { c.release_gpu(); })
    }
    fn acquire(&mut self) -> Acquire<rune_gpu::SurfaceTexture> {
        let comp = &mut self.compositor;
        self.core.acquire(self.rt.core_mut(), &mut || if let Some(c) = comp.as_mut() { c.release_gpu(); })
    }
    fn take_post_present_redraw(&mut self) -> bool { std::mem::replace(&mut self.core.post_present_redraw, false) }
    #[cfg(target_vendor = "apple")]
    fn sync_copy_src_before_acquire(&mut self) -> bool {
        let comp = &mut self.compositor;
        if self.core.recover_if_lost(self.rt.core_mut(), None, "before acquire", &mut || if let Some(c) = comp.as_mut() { c.release_gpu(); }) == Some(false) { return false; }
        let has_comp = comp.is_some();
        let ok = apple::sync_embed_copy_src(&self.core.gpu, self.core.surface.as_mut().map(|a| (&a.surface, &mut a.config, &mut a.copy_src)), &mut self.core.damage, &self.rt.core().instances, has_comp, self.rt.core().has_pending_frame_captures());
        if !ok && self.core.recover_if_lost(self.rt.core_mut(), None, "during COPY_SRC sync", &mut || if let Some(c) = comp.as_mut() { c.release_gpu(); }) == Some(true) {
            return apple::sync_embed_copy_src(&self.core.gpu, self.core.surface.as_mut().map(|a| (&a.surface, &mut a.config, &mut a.copy_src)), &mut self.core.damage, &self.rt.core().instances, has_comp, self.rt.core().has_pending_frame_captures());
        }
        ok
    }
    #[cfg(target_vendor = "apple")]
    fn needs_copy_src_upgrade(&self) -> bool { apple::embed_needs_copy_src_upgrade(&self.core.gpu, self.core.surface.as_ref().map(|a| (&a.config, a.copy_src)), &self.rt.core().instances, self.compositor.is_some(), self.rt.core().has_pending_frame_captures()) }
    #[cfg(target_vendor = "apple")]
    fn upgrade_copy_src(&mut self) -> bool {
        let comp = &mut self.compositor;
        if self.core.recover_if_lost(self.rt.core_mut(), None, "before COPY_SRC upgrade", &mut || if let Some(c) = comp.as_mut() { c.release_gpu(); }) == Some(false) { return false; }
        let ok = apple::upgrade_embed_copy_src(&self.core.gpu, self.core.surface.as_mut().map(|a| (&a.surface, &mut a.config, &mut a.copy_src)), &mut self.core.damage);
        if !ok && self.core.recover_if_lost(self.rt.core_mut(), None, "during COPY_SRC upgrade", &mut || if let Some(c) = comp.as_mut() { c.release_gpu(); }) == Some(true) {
            return apple::upgrade_embed_copy_src(&self.core.gpu, self.core.surface.as_mut().map(|a| (&a.surface, &mut a.config, &mut a.copy_src)), &mut self.core.damage);
        }
        ok
    }
    #[cfg(target_vendor = "apple")]
    fn settle_copy_src(&mut self) { apple::settle_embed_copy_src(self.core.surface.as_mut().map(|a| (&a.config, &mut a.copy_src)), &self.rt.core().instances, self.compositor.is_some(), self.core.had_pending_captures); }
    fn prepare(&mut self, drawable: rune_gpu::SurfaceTexture) -> PreparedEmbedFrame {
        #[cfg(target_vendor = "apple")]
        { self.core.had_pending_captures = self.rt.core().has_pending_frame_captures(); }
        self.core.prepare_draw(self.rt.core_mut(), drawable, self.compositor.is_some())
    }
    fn compositor_animating(&self) -> bool { self.compositor.as_ref().is_some_and(|c| c.animating()) || self.rt.core().frame.compositor_redraw_requested() }

    fn render(&mut self, prepared: &mut PreparedEmbedFrame, dt: f64, update_ms: f64) -> bool {
        let animating = if self.compositor.is_some() {
            let core: &mut LayerHostCore = &mut self.core;
            let args = CompositorArgs {
                device: &core.gpu.device, queue: &core.gpu.queue,
                encoder: &mut prepared.encoder, target: &prepared.target,
                format: prepared.format, size: prepared.size, dt, update_ms,
                ui: &mut core.renderer,
            };
            compositor::render(self.compositor.as_deref_mut(), &mut self.rt, args)
        } else {
            self.core.draw_default(self.rt.core_mut(), prepared);
            false
        };
        let captures = self.rt.core_mut().take_frame_captures();
        if !captures.is_empty() {
            let can_copy = self.core.surface.as_ref().is_some_and(|a| a.config.usage.contains(rune_gpu::TextureUsages::COPY_SRC));
            let scale = self.rt.core().env.scale;
            let srgb_blend = self.rt.core().srgb_blend();
            prepared.capture = crate::frame::capture::encode_gpu_captures(
                &self.core.gpu.device,
                &mut prepared.encoder,
                &prepared.frame.texture,
                can_copy,
                prepared.format,
                srgb_blend,
                prepared.size,
                scale,
                captures,
                &mut |id, res| self.frame_capture.send(id, res),
            );
        }
        let core: &mut LayerHostCore = &mut self.core;
        core.damage.finish(&core.renderer);
        animating
    }

    fn submit_and_present(&mut self, prepared: PreparedEmbedFrame) -> Instant {
        let comp = &mut self.compositor;
        self.core.submit_and_present(self.rt.core_mut(), prepared, self.frame_capture.sink(), &mut || if let Some(c) = comp.as_mut() { c.release_gpu(); })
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
        Presented::is_valid(&self.core.presented)
            && !self.core.reconfigure_owed()
            && !rt.has_pending_input()
            && self.core.renderer.srgb_blend() == rt.srgb_blend()
            && !self.compositor_animating()
    }

    fn unchanged(&mut self, animating: bool) -> bool {
        let (Some(presented), Some(attached)) = (&self.core.presented, &self.core.surface) else {
            return false;
        };
        let compositor = self.compositor.as_ref().map(|comp| comp.redraws_same(&self.rt));
        self.core.renderer.srgb_blend() == self.rt.core().srgb_blend()
            && quiet_frame_unchanged(presented, self.rt.core(), &attached.config, animating, compositor)
    }

    fn record_presented(&mut self, moving: bool) {
        let core: &mut LayerHostCore = &mut self.core;
        let Some(attached) = &core.surface else {
            core.presented = None;
            return;
        };
        // The instances are kept whether or not a compositor drew: one that can say it would
        // draw the same over them (`Compositor::redraws_same`) lets a quiet frame rest on them.
        Presented::settle_with_policy(
            &mut core.presented,
            self.rt.core(),
            &attached.config,
            PresentedSurface::default(),
            moving,
            None,
            true,
            false,
            false,
        );
    }
}

/// Whether a frame a timer alone woke, built over `presented`, can go without a drawable: it
/// draws what the surface already shows. `compositor` is the attached compositor's answer to
/// [`Compositor::redraws_same`], `None` when none is attached.
///
/// A compositor that says it would draw the same vouches for the instances it marked, which a
/// frame with no compositor's word never rests on (`Presented::unchanged_core_vouched`): an
/// effect drawn over marked instances would otherwise present a whole frame on every timer wake
/// while nothing on screen moved. One that says it would draw differently always presents.
pub(crate) fn quiet_frame_unchanged(
    presented: &Presented,
    rt: &RuntimeCore,
    config: &rune_gpu::SurfaceConfiguration,
    animating: bool,
    compositor: Option<bool>,
) -> bool {
    match compositor {
        None => presented.unchanged_core(rt, config, animating, None),
        Some(false) => false,
        Some(true) => presented.unchanged_core_vouched(rt, config, animating, None),
    }
}

mod options;
pub use options::{EmbedError, LayerHostOptions};
use options::select_embed_alpha_mode;

#[cfg(target_vendor = "apple")]
mod apple;
#[cfg(target_vendor = "apple")]
pub use apple::prewarm;
#[cfg(target_os = "ios")] pub(crate) use apple::prewarm_with_features;
#[cfg(target_os = "ios")]
mod erased;
#[cfg(target_os = "ios")]
pub(crate) use erased::ErasedLayerHost;

#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "android")]
pub(crate) use android::create_android_surface;

#[cfg(all(not(target_arch = "wasm32"), any(target_os = "windows", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))))]
mod desktop;

#[cfg(all(test, target_os = "macos"))]
#[path = "embed_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "embed_quiet_tests.rs"]
mod quiet_tests;

#[cfg(all(test, target_os = "macos"))]
mod framebuffer_tests;
