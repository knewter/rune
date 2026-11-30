//! Embedded `CAMetalLayer` host for UIKit, SwiftUI and AppKit views that own their own window
//! and event loop (e.g. a `UIViewRepresentable` driven by `CADisplayLink` on iOS), and the same
//! host on an Android `Surface` (a `SurfaceView` driven by `Choreographer`).

use std::ffi::c_void;
use std::sync::{Arc, OnceLock};

use crate::compose::{Compositor, Frame};
use crate::frame::clock::FrameClock;
use crate::render::{Gpu, Renderer};
use crate::runtime::{Env, Runtime, Waker};
use crate::time::Instant;
use crate::tooling::{AppSpec, runtime_for};

static SHARED_GPU: OnceLock<Result<Arc<Gpu>, String>> = OnceLock::new();

/// The insets an embedding host last reported (`LayerHost::set_safe_area`), in points.
#[cfg(target_os = "android")]
static SAFE_AREA: std::sync::Mutex<[f32; 4]> = std::sync::Mutex::new([0.0; 4]);

#[cfg(target_os = "android")]
pub(crate) fn safe_area() -> [f32; 4] {
    SAFE_AREA.lock().map(|a| *a).unwrap_or_default()
}

fn shared_gpu() -> Result<Arc<Gpu>, String> {
    SHARED_GPU
        .get_or_init(|| Gpu::try_new(Gpu::instance(), None).map(Arc::new))
        .clone()
}

/// Warms the shared Metal device and compiles the default `Bgra8Unorm` uber pipeline on a
/// background thread so the first embedded `LayerHost` opens without shader-compile latency.
pub fn prewarm() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        let _ = std::thread::Builder::new().name("rune-embed-prewarm".into()).spawn(|| {
            if let Ok(gpu) = shared_gpu() {
                let _ = Renderer::new(&gpu.device, wgpu::TextureFormat::Bgra8Unorm);
            }
        });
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
}

/// Drives one Rune [`Runtime`] and [`Renderer`] directly onto a `CAMetalLayer`.
///
/// Pause display-link calls while the host app is backgrounded on iOS: Metal forbids drawable
/// acquisition and command-buffer submission after `didEnterBackground`.
pub struct LayerHost<S: 'static> {
    gpu: Arc<Gpu>,
    /// `None` while Android has taken the `Surface` away (the app is in the background).
    surface: Option<wgpu::Surface<'static>>,
    config: wgpu::SurfaceConfiguration,
    renderer: Renderer,
    compositor: Option<Box<dyn Compositor<S>>>,
    rt: Runtime<S>,
    clock: FrameClock,
    suspended: bool,
    /// The surface refused its last configuration and is owed another try before the next
    /// frame ([`LayerHost::configure`]).
    reconfigure: bool,
    /// Whether the embedding host shows file dialogs itself ([`LayerHost::host_file_dialogs`]).
    hosts_file_dialogs: bool,
    /// The surface's alpha mode before [`LayerHost::set_translucent`] first changed it.
    #[cfg(target_os = "android")]
    resting_alpha: Option<wgpu::CompositeAlphaMode>,
}

impl<S: 'static> LayerHost<S> {
    /// Attaches a new Rune runtime and Metal surface to `layer` (`CAMetalLayer *`), blending in
    /// sRGB space (`srgb_blend = true`, matching Apple's native text compositing).
    ///
    /// # Safety
    /// `layer` must be a valid `CAMetalLayer` pointer that outlives this `LayerHost`, and surface
    /// creation / presentation must run on a thread allowed to touch that layer (the UI thread).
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
        if layer.is_null() {
            return Err("null CAMetalLayer pointer".into());
        }
        unsafe { Self::attach(wgpu::SurfaceTargetUnsafe::CoreAnimationLayer(layer), spec, state, viewport, scale, dark, wake) }
    }

    /// [`from_core_animation_layer`](Self::from_core_animation_layer) for an Android
    /// `ANativeWindow *` (`ANativeWindow_fromSurface`).
    ///
    /// # Safety
    /// `window` must be a valid `ANativeWindow` pointer until [`set_android_native_window`](Self::set_android_native_window)
    /// replaces it or this `LayerHost` is dropped: call that with null from `surfaceDestroyed`.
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
        let target = android_target(window).ok_or("null ANativeWindow pointer")?;
        unsafe { Self::attach(target, spec, state, viewport, scale, dark, wake) }
    }

    /// Whether frames keep their alpha, for a window Android shows over another app (a sheet
    /// over a scrim): the swapchain composites what is under the pixels Rune leaves clear, and
    /// the runtime clears to nothing. Call it after [`set_android_native_window`](Self::set_android_native_window),
    /// with the window's own `Surface` already translucent (`PixelFormat.TRANSLUCENT`). Returns
    /// whether the surface composites alpha; where it can't, frames stay opaque.
    ///
    /// Rune composes premultiplied, which is what Android blends: `PreMultiplied` where the
    /// driver names it, else `Inherit` (SurfaceFlinger's own premultiplied blend).
    #[cfg(target_os = "android")]
    pub fn set_translucent(&mut self, on: bool) -> bool {
        let resting = *self.resting_alpha.get_or_insert(self.config.alpha_mode);
        let wanted = on.then(|| {
            let caps = self.surface.as_ref()?.get_capabilities(&self.gpu.adapter);
            [wgpu::CompositeAlphaMode::PreMultiplied, wgpu::CompositeAlphaMode::Inherit].into_iter().find(|mode| caps.alpha_modes.contains(mode))
        }).flatten();
        let mode = wanted.unwrap_or(resting);
        if self.config.alpha_mode != mode {
            self.config.alpha_mode = mode;
            self.configure();
        }
        self.rt.transparent = wanted.is_some();
        self.rt.invalidate();
        wanted.is_some()
    }

    /// Draws into `window` from now on, keeping the runtime; null drops the surface, and frames
    /// draw nothing until the next window. Android destroys an app's `Surface` whenever it
    /// leaves the foreground.
    ///
    /// # Safety
    /// As [`from_android_native_window`](Self::from_android_native_window).
    #[cfg(target_os = "android")]
    pub unsafe fn set_android_native_window(&mut self, window: *mut c_void) -> Result<(), String> {
        // The old swapchain goes before a new one is made on what may be the same window.
        self.surface = None;
        let Some(target) = android_target(window) else { return Ok(()) };
        let surface = unsafe { self.gpu.instance.create_surface_unsafe(target).map_err(|e| format!("create_surface_unsafe: {e}"))? };
        self.surface = Some(surface);
        self.configure();
        Ok(())
    }

    unsafe fn attach(
        target: wgpu::SurfaceTargetUnsafe,
        spec: &AppSpec<S>,
        state: S,
        viewport: (f32, f32),
        scale: f32,
        dark: bool,
        wake: Waker,
    ) -> Result<Self, String> {
        let gpu = shared_gpu()?;
        let surface = unsafe { gpu.instance.create_surface_unsafe(target).map_err(|e| format!("create_surface_unsafe: {e}"))? };
        let scale = scale.max(1.0);
        let max_dim = gpu.device.limits().max_texture_dimension_2d.max(1);
        let px_w = ((viewport.0.max(1.0) * scale).round() as u32).clamp(1, max_dim);
        let px_h = ((viewport.1.max(1.0) * scale).round() as u32).clamp(1, max_dim);
        let srgb_blend = true;
        let (config, _) = crate::window::surface_config(&surface, &gpu.adapter, (px_w, px_h), srgb_blend)
            .ok_or_else(|| "the surface has no supported wgpu configuration".to_owned())?;
        surface.configure(&gpu.device, &config);
        let target_format = config.format.remove_srgb_suffix();
        // A device that refuses the renderer (a shader, a pipeline) is an error the host can
        // show, not wgpu's panic in its uncaptured-error handler across the host's FFI.
        let (mut renderer, refused) = crate::render::halves::scoped(&gpu.device, || Renderer::new(&gpu.device, target_format));
        if let Some(refused) = refused {
            return Err(format!("this GPU ({}) refused Rune's renderer: {refused}", gpu.adapter.get_info().name));
        }
        renderer.set_srgb_blend(true);

        let w = px_w as f32 / scale;
        let h = px_h as f32 / scale;
        let mut rt = runtime_for(spec, state, (w, h), Env::new(dark, scale), wake);
        rt.set_srgb_blend(true);
        rt.set_os_drag(false);
        let now = Instant::now();
        rt.wall_start = Some(now);
        rt.record_events = false;

        Ok(Self {
            gpu,
            surface: Some(surface),
            config,
            renderer,
            compositor: None,
            rt,
            clock: FrameClock::new(now),
            suspended: viewport.0 <= 0.0 || viewport.1 <= 0.0,
            reconfigure: false,
            hosts_file_dialogs: false,
            #[cfg(target_os = "android")]
            resting_alpha: None,
        })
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
        self.hosts_file_dialogs = hosted;
    }

    /// The file dialog a handler asked for and the host has not shown yet, marked shown: its
    /// id, kind and options. One at a time; nothing while one shows.
    pub fn take_file_dialog(&mut self) -> Option<(u64, crate::FileDialogKind, crate::FileDialogOptions)> {
        self.rt.take_file_dialog()
    }

    /// Answers dialog `id` with the chosen path, `Ok(None)` for a cancel, or the reason it could
    /// not show; its callback runs on the next frame.
    pub fn answer_file_dialog(&mut self, id: u64, result: crate::FileDialogResult) {
        self.rt.answer_file_dialog(id, result);
        self.rt.invalidate();
    }

    pub fn runtime_mut(&mut self) -> &mut Runtime<S> {
        &mut self.rt
    }

    /// Configures the surface with the host's current configuration, without wgpu's panic.
    ///
    /// wgpu waits for the GPU to finish what was submitted before it reconfigures a surface,
    /// and gives up after a bounded wait ("Failed to wait for GPU to come idle before
    /// reconfiguring the Surface"): Android resizing a window while it animates into
    /// picture-in-picture, or a rotation under load, is enough. Left to wgpu's default
    /// handler that refusal is a panic across the host's FFI and the window never draws
    /// again. Here it is remembered, and the next frame tries once more.
    fn configure(&mut self) {
        let Some(surface) = &self.surface else {
            self.reconfigure = false;
            return;
        };
        self.reconfigure = match crate::window::configure(surface, &self.gpu.device, &self.config) {
            Ok(()) => false,
            Err(error) => {
                eprintln!("rune: the surface was not configured, and is tried again: {error}");
                true
            }
        };
    }

    /// Updates the viewport in points and display scale, reconfiguring the Metal swapchain only
    /// when its clamped device-pixel dimensions change.
    pub fn resize(&mut self, viewport: (f32, f32), scale: f32) {
        if viewport.0 <= 0.0 || viewport.1 <= 0.0 {
            self.suspended = true;
            return;
        }
        self.suspended = false;
        let scale = scale.max(1.0);
        let max_dim = self.gpu.device.limits().max_texture_dimension_2d.max(1);
        let px_w = ((viewport.0 * scale).round() as u32).clamp(1, max_dim);
        let px_h = ((viewport.1 * scale).round() as u32).clamp(1, max_dim);
        if self.config.width != px_w || self.config.height != px_h {
            self.config.width = px_w;
            self.config.height = px_h;
            self.configure();
        }
        self.rt.set_viewport((px_w as f32 / scale, px_h as f32 / scale), scale);
    }

    /// The system bars, display cutout and soft keyboard over the view, in points (top, right,
    /// bottom, left), as `Cx::safe_area` reports them. The view runs again when they change.
    #[cfg(target_os = "android")]
    pub fn set_safe_area(&mut self, insets: [f32; 4]) {
        let Ok(mut area) = SAFE_AREA.lock() else { return };
        if *area == insets { return; }
        *area = insets;
        drop(area);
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
        (self.visible() && self.compositor.as_ref().is_some_and(|c| c.animating())) || self.rt.wants_frame()
    }

    /// Whether frames can be shown: a surface is attached and the viewport is not empty.
    pub fn visible(&self) -> bool {
        self.surface.is_some() && !self.suspended
    }

    /// Steps animations and layout to `Instant::now()` and presents one Metal frame.
    pub fn frame(&mut self) -> EmbedFrame {
        if self.suspended {
            return EmbedFrame::default();
        }
        // A configuration the surface refused is tried again before anything is drawn into it:
        // a frame drawn at the old size would be presented stretched, and one that cannot be
        // configured yet is asked for again.
        if self.reconfigure {
            self.configure();
            if self.reconfigure {
                return EmbedFrame { animating: true, ..EmbedFrame::default() };
            }
        }
        let Some(surface) = &self.surface else { return EmbedFrame::default() };
        let t0 = Instant::now();
        // A compositor's own motion (a backdrop easing toward its tilt, a theme fade) is running
        // motion too, as the window host counts it (`window::presented::composing`): it gets
        // the real gap, or it would step one 120 Hz frame per frame and crawl on a slow device.
        let composing = self.compositor.as_ref().is_some_and(|c| c.animating());
        let (animating, dt) = self.clock.advance(&mut self.rt, t0, composing);
        let update_ms = t0.elapsed().as_secs_f64() * 1000.0;
        crate::clipboard::flush_memory(&mut self.rt);
        if self.rt.popup_menu().is_some() {
            self.rt.cancel_popups();
        }
        if !self.hosts_file_dialogs {
            self.rt.refuse_file_dialog("native file dialogs are unsupported in embedded views");
        }

        let comp_animating = self.compositor.as_ref().is_some_and(|c| c.animating());
        let frame = match surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(f) | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.configure();
                return EmbedFrame { animating: true, ..EmbedFrame::default() };
            }
            _ => return EmbedFrame { animating: animating || comp_animating || self.rt.wants_frame(), ..EmbedFrame::default() },
        };

        let target = frame.texture.create_view(&wgpu::TextureViewDescriptor {
            format: Some(self.renderer.format()),
            ..Default::default()
        });
        self.renderer.upload_images(&self.gpu.device, &self.gpu.queue, &mut self.rt.images);
        // `El::surface` content (video): a window prepares it beside the instances, and so does
        // this host, or a surface draws nothing.
        self.renderer.prepare_surfaces(&self.gpu.device, &self.gpu.queue, &self.rt.surfaces, (self.config.width, self.config.height));
        let mut encoder = self.gpu.device.create_command_encoder(&Default::default());
        let size = (self.config.width, self.config.height);
        let format = self.renderer.format();
        if let Some(comp) = &mut self.compositor {
            let mut f = Frame {
                device: &self.gpu.device,
                queue: &self.gpu.queue,
                encoder: &mut encoder,
                target: &target,
                format,
                size,
                dt,
                update_ms,
                rt: &mut self.rt,
                ui: &mut self.renderer,
            };
            comp.render(&mut f);
        } else {
            self.renderer.prepare(
                &self.gpu.device,
                &self.gpu.queue,
                &mut self.rt.text.atlas,
                &self.rt.instances,
                size,
            );
            self.renderer.draw(&mut encoder, &target, self.rt.clear_color());
        }
        self.renderer.submit(&self.gpu.queue, encoder);
        self.gpu.queue.present(frame);

        let cpu_us = t0.elapsed().as_micros() as u64;
        let wake_after_secs = self.rt.wake_deadline().and_then(|d| {
            let elapsed = self.rt.wall_start?.elapsed().as_secs_f64();
            Some((d - elapsed).max(0.0))
        });
        let comp_animating = self.compositor.as_ref().is_some_and(|c| c.animating());
        let runtime_ticking = animating || self.rt.wants_frame();
        EmbedFrame {
            drew: true,
            animating: runtime_ticking || comp_animating,
            wake_after_secs,
            cpu_us,
            composing_only: comp_animating && !runtime_ticking,
        }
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

    use objc2_video::{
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
        let layer: Retained<AnyObject> = unsafe { msg_send![AnyClass::get(c"CAMetalLayer").expect("QuartzCore"), new] };
        let seen = Arc::new(AtomicU32::new(0));
        let view = |_: &(), _: &mut Cx<()>| -> El { col().size(120.0, 80.0).child(effect(42).size(60.0, 20.0)) };
        let spec = AppSpec::new("embed-test", (120.0, 80.0), || (), view);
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
}
