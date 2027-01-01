//! [`LayerHost`] without a GPU: the CPU renderer Rune's own `RuneView` falls back to
//! ([`CpuSurface`]), drawing the same runtime into the embedding app's `ANativeWindow`.
//!
//! Vulkan always comes first. The CPU takes over when Vulkan is refused as the host is made, or
//! when a device is lost in use and cannot be made again. After a loss, the next window asks for
//! Vulkan once more; a phone that never had it is not asked again on every return to the app.

use std::ffi::c_void;
use std::ops::{Deref, DerefMut};

use crate::frame::clock::FrameClock;
use crate::frame::encoded::FrameReports;
use crate::frame::stage::HostObservability;
use crate::platform::android::surface::ChoreographerTarget;
use crate::platform::android::surface::cpu::CpuSurface;
use crate::platform::embed_frame::FrameSummary;
use crate::platform::target_hooks::android::TypedAndroidDrawTarget;
use crate::runtime::RuntimeCore;
use crate::time::Instant;

use super::super::{EmbedError, LayerHost, LayerHostCore};

/// What a [`LayerHost`] draws with on Android.
pub(in super::super) enum LayerCore {
    Gpu(Box<LayerHostCore>),
    Cpu(Box<CpuLayer>),
}

/// The GPU's core. Every path a CPU layer can take asks which it is first; only a GPU frame and
/// a GPU's own window reach this.
impl Deref for LayerCore {
    type Target = LayerHostCore;
    #[track_caller]
    fn deref(&self) -> &LayerHostCore {
        match self {
            Self::Gpu(core) => core,
            Self::Cpu(_) => unreachable!("a CPU layer has no GPU core"),
        }
    }
}

impl DerefMut for LayerCore {
    #[track_caller]
    fn deref_mut(&mut self) -> &mut LayerHostCore {
        match self {
            Self::Gpu(core) => core,
            Self::Cpu(_) => unreachable!("a CPU layer has no GPU core"),
        }
    }
}

/// What a surface is made with, and made again with when a lost GPU comes back.
#[derive(Clone, Copy)]
struct SurfaceWants {
    wide_color: bool,
    wide_color_blend: crate::WideColorBlend,
    wide_color_depth: crate::WideColorDepth,
    transparent: bool,
    frame_latency: Option<u32>,
    /// The GPU features the app's compositor draws with.
    features: rune_gpu::Features,
}

/// The CPU renderer in a GPU core's place.
pub(in super::super) struct CpuLayer {
    surface: CpuSurface,
    clock: FrameClock,
    reports: FrameReports,
    wants: SurfaceWants,
    /// Frames keep their alpha ([`LayerHost::set_translucent`]).
    translucent: bool,
    viewport: (f32, f32),
    scale: f32,
    suspended: bool,
    /// Why there is no GPU, for the host's log.
    reason: String,
    /// A GPU drew here before it was lost, so the next window asks for it again.
    had_gpu: bool,
}

impl CpuLayer {
    /// # Safety
    /// As [`CpuSurface::attach_native_window`].
    unsafe fn attach(
        window: *mut c_void,
        viewport: (f32, f32),
        scale: f32,
        wants: SurfaceWants,
        reason: String,
        had_gpu: bool,
    ) -> Result<Box<Self>, String> {
        let mut layer = Box::new(Self {
            surface: CpuSurface::new(),
            clock: FrameClock::new(crate::time::now()),
            reports: FrameReports::default(),
            wants,
            translucent: false,
            viewport,
            scale,
            suspended: true,
            reason,
            had_gpu,
        });
        // SAFETY: the caller upholds the window's lifetime.
        unsafe { layer.attach_window(window, viewport, scale)? };
        let msg = format!("the embedded layer has no GPU ({}); using the CPU renderer", layer.reason);
        eprintln!("rune: {msg}");
        rune_core::diagnostic::emit(
            rune_core::diagnostic::DiagnosticSubsystem::Surface,
            rune_core::diagnostic::DiagnosticSeverity::Degraded,
            rune_core::diagnostic::DiagnosticCode::SurfaceCpuFallback,
            None,
            &msg,
        );
        Ok(layer)
    }

    /// # Safety
    /// As [`CpuSurface::attach_native_window`].
    unsafe fn attach_window(&mut self, window: *mut c_void, viewport: (f32, f32), scale: f32) -> Result<(), String> {
        // SAFETY: the caller upholds the window's lifetime.
        let (logical, scale) = unsafe { self.surface.attach_native_window(window.cast(), viewport, scale)? };
        // A size of nothing is attached all the same, and drawn into once it is given one.
        self.suspended = !(viewport.0 > 0.0 && viewport.1 > 0.0);
        (self.viewport, self.scale) = (logical, scale);
        Ok(())
    }

    pub(in super::super) fn reason(&self) -> &str {
        &self.reason
    }

    pub(in super::super) fn has_surface(&self) -> bool {
        self.surface.is_attached()
    }

    pub(in super::super) fn visible(&self) -> bool {
        self.surface.is_attached() && !self.suspended
    }

    pub(in super::super) fn is_transparent(&self) -> bool {
        self.wants.transparent
    }

    pub(in super::super) fn redraw_needed(&mut self) {
        self.surface.present_again();
    }

    pub(in super::super) fn detach_surface(&mut self) {
        self.surface.detach_surface();
        self.suspended = true;
    }

    pub(in super::super) fn trim_memory(&mut self, all: bool) {
        self.surface.trim_memory(all);
    }

    pub(in super::super) fn set_translucent(&mut self, rt: &mut RuntimeCore, on: bool) -> bool {
        self.translucent = on;
        let translucent = on || self.wants.transparent;
        rt.set_transparent(translucent);
        if translucent {
            rt.set_subpixel_order(crate::text::SubpixelOrder::Flat);
        }
        rt.invalidate();
        // The painter writes premultiplied RGBA, which is what Android composites.
        on && self.has_surface()
    }

    pub(in super::super) fn resize(&mut self, rt: &mut RuntimeCore, viewport: (f32, f32), scale: f32) {
        let Some((logical, scale)) = self.surface.resize(viewport, scale) else {
            self.suspended = true;
            return;
        };
        self.suspended = !self.surface.is_attached();
        (self.viewport, self.scale) = (logical, scale);
        rt.set_viewport(logical, scale);
    }
}

impl LayerCore {
    /// The layer on Vulkan, or on the CPU when Vulkan is refused. An app that brought its own
    /// device (`App::with_gpu`) gets the refusal instead, as `RuneView`'s own host gives it.
    ///
    /// # Safety
    /// As [`LayerHost::from_native_window`].
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn from_native_window_with(
        native_window: *mut c_void,
        viewport: (f32, f32),
        scale: f32,
        wide_color: bool,
        wide_color_blend: crate::WideColorBlend,
        wide_color_depth: crate::WideColorDepth,
        transparent: bool,
        frame_latency: Option<u32>,
        features: rune_gpu::Features,
        initial_gpu: Option<std::sync::Arc<crate::render::Gpu>>,
    ) -> Result<(Self, (f32, f32), f32, Instant), EmbedError> {
        let explicit_gpu = initial_gpu.is_some();
        // SAFETY: the caller upholds the window's lifetime.
        let refused = match unsafe {
            LayerHostCore::from_native_window_with(
                native_window, viewport, scale, wide_color, wide_color_blend, wide_color_depth, transparent, frame_latency, features,
                initial_gpu,
            )
        } {
            Ok((core, size, scale, now)) => return Ok((Self::Gpu(core), size, scale, now)),
            Err(refused) if explicit_gpu => return Err(refused),
            Err(refused) => refused,
        };
        let wants = SurfaceWants { wide_color, wide_color_blend, wide_color_depth, transparent, frame_latency, features };
        // SAFETY: as above; the refused surface was dropped, so nothing else draws on the window.
        match unsafe { CpuLayer::attach(native_window, viewport, scale, wants, refused.to_string(), false) } {
            Ok(layer) => {
                let (size, scale) = (layer.viewport, layer.scale);
                Ok((Self::Cpu(layer), size, scale, crate::time::now()))
            }
            Err(error) => Err(EmbedError::Surface(format!("{refused}; and the CPU renderer could not take the window: {error}"))),
        }
    }

    /// Asks for what a compositor draws with, now or when a GPU takes the layer back.
    pub(in super::super) fn request_features(&mut self, features: rune_gpu::Features) {
        match self {
            Self::Gpu(core) => core.requested_features |= features,
            Self::Cpu(cpu) => cpu.wants.features |= features,
        }
    }

    pub(super) fn viewport_and_scale(&self) -> ((f32, f32), f32) {
        match self {
            Self::Gpu(core) => (core.viewport, core.scale),
            Self::Cpu(cpu) => (cpu.viewport, cpu.scale),
        }
    }

    /// Readies `rt` for this host, before its first frame.
    pub(super) fn configure_runtime(&mut self, rt: &mut RuntimeCore, now: Instant) {
        let cpu = match self {
            Self::Gpu(core) => return core.configure_runtime(rt, now),
            Self::Cpu(cpu) => cpu,
        };
        rt.set_os_drag(false);
        rt.set_pointer_lock_supported(false);
        rt.set_transparent(cpu.wants.transparent);
        if cpu.wants.transparent {
            rt.set_subpixel_order(crate::text::SubpixelOrder::Flat);
        }
        rt.wall_start = Some(now);
        rt.frame.set_record_events(false);
    }

    /// Puts the CPU renderer in a GPU core's place, on the window it drew into. Left as it was,
    /// with the reason, when the CPU cannot take the window either.
    fn fall_back(&mut self, window: *mut c_void, reason: String) -> Result<(), String> {
        let Self::Gpu(core) = self else { return Ok(()) };
        if core.explicit_gpu {
            return Err(reason);
        }
        let wants = SurfaceWants {
            wide_color: core.wide_color,
            wide_color_blend: core.wide_color_blend,
            wide_color_depth: core.wide_color_depth,
            transparent: core.transparent,
            frame_latency: core.frame_latency,
            features: core.requested_features,
        };
        let (viewport, scale, translucent, had_gpu) = (core.viewport, core.scale, core.translucent, core.has_presented);
        // The swapchain leaves the window before the CPU locks it.
        core.detach_surface();
        crate::platform::android::prewarm::invalidate_gpu(&core.gpu);
        // SAFETY: `window` is the one the host attached and has not taken back.
        let mut layer = unsafe { CpuLayer::attach(window, viewport, scale, wants, reason, had_gpu)? };
        layer.translucent = translucent;
        *self = Self::Cpu(layer);
        Ok(())
    }
}

impl<S: 'static> LayerHost<S> {
    /// Attaches `window` to a layer the CPU draws: on Vulkan again when a GPU was only lost,
    /// else on the CPU. `None` when the GPU draws this layer and attaches it itself.
    ///
    /// # Safety
    /// As [`Self::attach_native_window`].
    pub(super) unsafe fn attach_without_gpu(
        &mut self,
        window: *mut c_void,
        viewport: (f32, f32),
        scale: f32,
    ) -> Option<Result<(), String>> {
        let LayerCore::Cpu(cpu) = &mut self.core else { return None };
        cpu.detach_surface();
        if cpu.had_gpu {
            let (wants, translucent) = (cpu.wants, cpu.translucent);
            // SAFETY: the caller upholds the window's lifetime.
            match unsafe {
                LayerHostCore::from_native_window_with(
                    window, viewport, scale, wants.wide_color, wants.wide_color_blend, wants.wide_color_depth,
                    wants.transparent, wants.frame_latency, wants.features, None,
                )
            } {
                Ok((mut core, size, scale, _)) => {
                    self.take_gpu(&mut core, size, scale, translucent);
                    self.core = LayerCore::Gpu(core);
                    return Some(Ok(()));
                }
                Err(error) => {
                    cpu.had_gpu = false;
                    cpu.reason = error.to_string();
                }
            }
        }
        // SAFETY: as above.
        if let Err(error) = unsafe { cpu.attach_window(window, viewport, scale) } {
            return Some(Err(error));
        }
        self.rt.core_mut().set_viewport(cpu.viewport, cpu.scale);
        self.rt.core_mut().invalidate();
        Some(Ok(()))
    }

    /// Gives a runtime the CPU drew to a GPU: its atlases go up whole, since the new renderer's
    /// textures are empty.
    fn take_gpu(&mut self, core: &mut LayerHostCore, size: (f32, f32), scale: f32, translucent: bool) {
        let rt = self.rt.core_mut();
        _ = rt.set_renderer_kind(crate::RendererKind::Gpu);
        _ = rt.set_render_tier(None);
        rt.set_viewport(size, scale);
        rt.set_outline_gliding(core.gpu.outline_gliding());
        if let Some(attached) = &core.surface {
            let target = crate::window::blend_target(attached.config.format, rt.srgb_blend());
            crate::window::rebuild_renderer_core(&core.gpu.device, &mut core.renderer, target, rt);
        }
        rt.invalidate_text_atlas();
        rt.images.invalidate();
        rt.invalidate();
        if translucent {
            core.set_translucent(rt, true);
        }
    }

    /// The frame of a layer the GPU does not draw, and the hand-over to it when the GPU was lost
    /// since the last one. `None` when the GPU draws the frame.
    pub(in super::super) fn frame_without_gpu(&mut self, target: Option<Instant>) -> Option<FrameSummary> {
        if let LayerCore::Gpu(core) = &self.core {
            if core.suspended || core.surface.is_none() || !core.gpu.is_lost() {
                return None;
            }
            let (window, viewport, scale) = (core.window as *mut c_void, core.viewport, core.scale);
            // SAFETY: `core.window` is the window the host attached and has not taken back.
            let error = match unsafe { self.attach_native_window(window, viewport, scale) } {
                Ok(()) if matches!(&self.core, LayerCore::Gpu(_)) => return None,
                Ok(()) => None,
                Err(error) => Some(error),
            };
            if let Some(error) = error {
                eprintln!("rune: the lost GPU could not be replaced: {error}");
                return Some(FrameSummary::default());
            }
        }
        let LayerCore::Cpu(cpu) = &mut self.core else { return None };
        if !cpu.visible() {
            return Some(FrameSummary::default());
        }
        let transparent = cpu.translucent || cpu.wants.transparent;
        let mut page = TypedAndroidDrawTarget {
            rt: &mut self.rt,
            compositor: &mut self.compositor,
            on_frame_drawn: &mut None,
        };
        let drawn = cpu.surface.draw_page(
            &mut cpu.clock,
            &mut page,
            transparent,
            ChoreographerTarget { frame_start: target, expected_present: None },
            None,
            self.frame_capture.sink(),
            &mut cpu.reports,
            &HostObservability::default(),
            &mut None,
        );
        Some(match drawn {
            Ok(frame) => FrameSummary {
                drew: frame.drew,
                animating: frame.animating,
                wake_after_secs: frame.wake_after_secs,
                cpu_us: frame.cpu_us,
                ..FrameSummary::default()
            },
            Err(error) => {
                eprintln!("rune: the CPU renderer could not draw the embedded layer: {error}");
                FrameSummary::default()
            }
        })
    }

    /// Hands a layer whose GPU refused `window` to the CPU.
    pub(super) fn fall_back_to_cpu(&mut self, window: *mut c_void, viewport: (f32, f32), scale: f32, reason: String) -> Result<(), String> {
        if let LayerCore::Gpu(core) = &mut self.core {
            (core.viewport, core.scale) = (viewport, scale);
        }
        self.core.fall_back(window, reason)?;
        if let Some(compositor) = self.compositor.as_mut() {
            compositor.release_gpu();
        }
        let (viewport, scale) = self.core.viewport_and_scale();
        self.rt.core_mut().set_viewport(viewport, scale);
        self.rt.core_mut().invalidate();
        Ok(())
    }
}
