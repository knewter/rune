//! A canvas drawn through its WebGL2 context.

use core::cell::{Cell, RefCell};
use core::fmt;

use crate::types::{
    CompositeAlphaMode, DisplayHdrInfo, ErrorFilter, PresentMode, SurfaceCapabilities,
    SurfaceColorSpace, SurfaceColorSpaces, SurfaceConfiguration, SurfaceFormatCapabilities,
    TextureUsages,
};

use super::convert;
use super::device::{Adapter, Device};
use super::resources::{Queue, Texture};

#[derive(Debug)]
pub enum CurrentSurfaceTexture {
    Success(SurfaceTexture),
    Suboptimal(SurfaceTexture),
    Timeout,
    Occluded,
    Outdated,
    Lost,
    Validation,
}

/// The canvas's next frame.
#[derive(Debug)]
pub struct SurfaceTexture {
    pub texture: Texture,
    pub suboptimal: bool,
    raw: wgpu::SurfaceTexture,
    queue: Queue,
}

impl PartialEq for SurfaceTexture {
    fn eq(&self, other: &Self) -> bool {
        self.texture == other.texture && self.suboptimal == other.suboptimal
    }
}
impl Eq for SurfaceTexture {}

impl SurfaceTexture {
    /// Copies the frame to the canvas. Unlike WebGPU's, a frame dropped unpresented never shows.
    pub fn present(self) {
        self.queue.raw().present(self.raw);
    }
}

pub struct Surface<'window> {
    raw: wgpu::Surface<'window>,
    /// The queue of the device it was last configured for, which presents its frames.
    queue: RefCell<Option<Queue>>,
    last_configure_error: Cell<Option<String>>,
}

impl fmt::Debug for Surface<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Surface").field("configured", &self.queue.borrow().is_some()).finish()
    }
}

impl<'window> Surface<'window> {
    pub(super) const fn new(raw: wgpu::Surface<'window>) -> Self {
        Self { raw, queue: RefCell::new(None), last_configure_error: Cell::new(None) }
    }

    pub(super) const fn raw(&self) -> &wgpu::Surface<'window> {
        &self.raw
    }

    #[must_use]
    pub fn get_capabilities(&self, adapter: &Adapter) -> SurfaceCapabilities {
        let caps = self.raw.get_capabilities(adapter.raw());
        let formats: Vec<_> = caps.formats.iter().copied().map(convert::from_format).collect();
        SurfaceCapabilities {
            // A WebGL2 canvas holds sRGB and nothing wider.
            format_capabilities: formats
                .iter()
                .map(|&format| SurfaceFormatCapabilities {
                    format,
                    color_spaces: SurfaceColorSpaces::SRGB,
                })
                .collect(),
            formats,
            present_modes: caps.present_modes.iter().copied().map(convert::from_present_mode).collect(),
            alpha_modes: caps.alpha_modes.iter().copied().map(convert::from_alpha_mode).collect(),
            usages: convert::from_texture_usages(caps.usages),
        }
    }

    #[must_use]
    pub fn get_default_config(
        &self,
        adapter: &Adapter,
        width: u32,
        height: u32,
    ) -> Option<SurfaceConfiguration> {
        let format = *self.get_capabilities(adapter).formats.first()?;
        Some(SurfaceConfiguration {
            usage: TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space: SurfaceColorSpace::Auto,
            width: width.max(1),
            height: height.max(1),
            present_mode: PresentMode::Fifo,
            desired_maximum_frame_latency: 2,
            alpha_mode: CompositeAlphaMode::Opaque,
            view_formats: Vec::new(),
        })
    }

    /// Sizes the canvas and the frame drawn into it. A refusal is kept for
    /// [`Self::take_configure_error`] and leaves the surface unconfigured.
    pub fn configure(&self, device: &Device, config: &SurfaceConfiguration) {
        let scope = device.push_error_scope(ErrorFilter::Validation);
        self.raw.configure(
            device.raw(),
            &wgpu::SurfaceConfiguration {
                usage: convert::texture_usages(config.usage),
                format: convert::format(config.format),
                color_space: convert::surface_color_space(config.color_space),
                width: config.width,
                height: config.height,
                present_mode: convert::present_mode(config.present_mode),
                desired_maximum_frame_latency: config.desired_maximum_frame_latency,
                alpha_mode: convert::alpha_mode(config.alpha_mode),
                view_formats: config.view_formats.iter().copied().map(convert::format).collect(),
            },
        );
        let refused = scope.pop().into_inner().map(|err| err.to_string());
        *self.queue.borrow_mut() = refused.is_none().then(|| device.queue().clone());
        self.last_configure_error.set(refused);
    }

    #[must_use]
    pub fn display_hdr_info(&self, _adapter: &Adapter) -> DisplayHdrInfo {
        DisplayHdrInfo::default()
    }

    pub fn unconfigure(&self) {
        *self.queue.borrow_mut() = None;
        self.last_configure_error.set(None);
    }

    #[doc(hidden)]
    #[must_use]
    pub fn take_configure_error(&self) -> Option<String> {
        self.last_configure_error.take()
    }

    #[must_use]
    pub const fn take_present_uncommitted(&self) -> bool {
        false
    }

    #[must_use]
    pub fn get_current_texture(&self) -> CurrentSurfaceTexture {
        let Some(queue) = self.queue.borrow().clone() else {
            return CurrentSurfaceTexture::Lost;
        };
        let frame = |raw: wgpu::SurfaceTexture, suboptimal| SurfaceTexture {
            texture: Texture::of_surface(raw.texture.clone()),
            suboptimal,
            raw,
            queue,
        };
        match self.raw.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(raw) => CurrentSurfaceTexture::Success(frame(raw, false)),
            wgpu::CurrentSurfaceTexture::Suboptimal(raw) => {
                CurrentSurfaceTexture::Suboptimal(frame(raw, true))
            }
            wgpu::CurrentSurfaceTexture::Timeout => CurrentSurfaceTexture::Timeout,
            wgpu::CurrentSurfaceTexture::Occluded => CurrentSurfaceTexture::Occluded,
            wgpu::CurrentSurfaceTexture::Outdated => CurrentSurfaceTexture::Outdated,
            wgpu::CurrentSurfaceTexture::Lost => CurrentSurfaceTexture::Lost,
            wgpu::CurrentSurfaceTexture::Validation => CurrentSurfaceTexture::Validation,
        }
    }
}
