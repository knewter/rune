//! Framebuffers and swapchain image views that outlive a command encoder.
//!
//! A framebuffer used to live in its command encoder's cache, which
//! `reset_all` emptied every time the encoder was recycled -- every
//! submission. Some drivers do real work for each new framebuffer: on
//! Imagination's (PowerVR) the first render pass over one allocates a
//! hardware render target, and destroying it queues the render target's
//! release on a worker thread. A window redrawn at the display's rate then
//! allocates and frees render targets hundreds of times a second while it
//! draws the same passes into the same images.
//!
//! So the cache lives on the device. A framebuffer is created the first time
//! a render pass draws into a set of attachments and is destroyed when one
//! of those attachments is: [`FramebufferCache::evict`] is called from
//! `destroy_texture_view` (and for an encoder's temporary views when the
//! encoder goes), by which time no submitted work refers to the view, and so
//! none to a framebuffer over it.
//!
//! A swapchain image is handed out as a new texture on every acquire, and an
//! application makes a new view of it every frame, so its framebuffer's key
//! would never repeat. The swapchain therefore names each of its images with
//! one identity for its whole life, and [`SurfaceViews`] keeps one view per
//! image and descriptor: a view of a swapchain image is made once and shared
//! by every frame that asks for the same one, and destroyed (with the
//! framebuffers over it) only when the swapchain releases its images.

use alloc::vec::Vec;

use ash::vk;
use naga::FastHashMap;

use super::{FramebufferKey, IdentifiedTextureView, ResourceIdentity};

/// The device's framebuffers, by render pass, attachments and extent.
#[derive(Default)]
pub(super) struct FramebufferCache {
    map: FastHashMap<FramebufferKey, vk::Framebuffer>,
}

impl FramebufferCache {
    /// The framebuffer for `key`, made by `create` the first time it is asked for.
    pub(super) fn get_or_create<E>(
        &mut self,
        key: FramebufferKey,
        create: impl FnOnce(&FramebufferKey) -> Result<vk::Framebuffer, E>,
    ) -> Result<vk::Framebuffer, E> {
        if let Some(&raw) = self.map.get(&key) {
            return Ok(raw);
        }
        let raw = create(&key)?;
        self.map.insert(key, raw);
        Ok(raw)
    }

    /// Forgets every framebuffer that draws into `view`, returning them for
    /// the caller to destroy.
    pub(super) fn evict(&mut self, view: ResourceIdentity<vk::ImageView>) -> Vec<vk::Framebuffer> {
        let mut gone = Vec::new();
        self.map.retain(|key, raw| {
            let keep = !key.attachment_identities.contains(&view);
            if !keep {
                gone.push(*raw);
            }
            keep
        });
        gone
    }

    /// Forgets every framebuffer, returning them for the caller to destroy.
    pub(super) fn drain(&mut self) -> Vec<vk::Framebuffer> {
        self.map.drain().map(|(_, raw)| raw).collect()
    }

    pub(super) fn len(&self) -> usize {
        self.map.len()
    }
}

/// What a view of a swapchain image is made with.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) struct SurfaceViewKey {
    pub(super) texture: ResourceIdentity<vk::Image>,
    pub(super) format: vk::Format,
    pub(super) view_type: vk::ImageViewType,
    /// Aspect, base mip, mip count, base layer, layer count.
    pub(super) range: [u32; 5],
    pub(super) usage: vk::ImageUsageFlags,
}

/// One view of each swapchain image per descriptor, for the swapchain's life.
#[derive(Default)]
pub(super) struct SurfaceViews {
    map: FastHashMap<SurfaceViewKey, IdentifiedTextureView>,
}

impl SurfaceViews {
    /// The view for `key`, made by `create` the first time it is asked for.
    pub(super) fn get_or_create<E>(
        &mut self,
        key: SurfaceViewKey,
        create: impl FnOnce() -> Result<IdentifiedTextureView, E>,
    ) -> Result<IdentifiedTextureView, E> {
        if let Some(&view) = self.map.get(&key) {
            return Ok(view);
        }
        let view = create()?;
        self.map.insert(key, view);
        Ok(view)
    }

    /// Forgets every view of the images in `textures`, returning them for
    /// the caller to destroy (after evicting their framebuffers).
    pub(super) fn release(
        &mut self,
        textures: &[ResourceIdentity<vk::Image>],
    ) -> Vec<IdentifiedTextureView> {
        let mut gone = Vec::new();
        self.map.retain(|key, view| {
            let keep = !textures.contains(&key.texture);
            if !keep {
                gone.push(*view);
            }
            keep
        });
        gone
    }

    /// Forgets every view, returning them for the caller to destroy.
    pub(super) fn drain(&mut self) -> Vec<IdentifiedTextureView> {
        self.map.drain().map(|(_, view)| view).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vulkan::ResourceIdentityFactory;
    use ash::vk::Handle;

    fn key(
        pass: u64,
        views: &[IdentifiedTextureView],
    ) -> FramebufferKey {
        let mut key = FramebufferKey {
            raw_pass: vk::RenderPass::from_raw(pass),
            attachment_identities: Default::default(),
            attachment_views: Default::default(),
            extent: wgt::Extent3d { width: 8, height: 8, depth_or_array_layers: 1 },
        };
        for view in views {
            key.push_view(*view);
        }
        key
    }

    fn views(n: u64) -> Vec<IdentifiedTextureView> {
        let ids = ResourceIdentityFactory::<vk::ImageView>::new();
        (0..n)
            .map(|k| IdentifiedTextureView { raw: vk::ImageView::from_raw(100 + k), identity: ids.next() })
            .collect()
    }

    #[test]
    fn the_same_passes_into_the_same_views_make_one_framebuffer() {
        let views = views(2);
        let mut cache = FramebufferCache::default();
        let mut made = 0;
        for _frame in 0..3 {
            for (pass, view) in [(1, views[0]), (2, views[1])] {
                cache
                    .get_or_create::<()>(key(pass, &[view]), |_| {
                        made += 1;
                        Ok(vk::Framebuffer::from_raw(1000 + made))
                    })
                    .unwrap();
            }
        }
        assert_eq!(made, 2);
        assert_eq!(cache.len(), 2);
    }

    #[test]
    fn a_destroyed_view_leaves_no_framebuffer_behind() {
        let views = views(3);
        let mut cache = FramebufferCache::default();
        let both = cache
            .get_or_create::<()>(key(1, &[views[0], views[1]]), |_| Ok(vk::Framebuffer::from_raw(7)))
            .unwrap();
        let other = cache
            .get_or_create::<()>(key(1, &[views[2]]), |_| Ok(vk::Framebuffer::from_raw(8)))
            .unwrap();
        // The second attachment goes between two passes.
        assert_eq!(cache.evict(views[1].identity), [both]);
        assert_eq!(cache.len(), 1);
        assert!(cache.evict(views[1].identity).is_empty());
        // A pass over a new view makes a new framebuffer; the other is kept.
        let fresh = views_after(&views);
        let mut made = false;
        cache
            .get_or_create::<()>(key(1, &[views[0], fresh]), |_| {
                made = true;
                Ok(vk::Framebuffer::from_raw(9))
            })
            .unwrap();
        assert!(made);
        assert_eq!(
            cache.get_or_create::<()>(key(1, &[views[2]]), |_| panic!("kept")).unwrap(),
            other
        );
    }

    fn views_after(views: &[IdentifiedTextureView]) -> IdentifiedTextureView {
        // A new view may reuse a destroyed view's handle; its identity is new.
        let ids = ResourceIdentityFactory::<vk::ImageView>::new();
        for _ in 0..=views.len() {
            ids.next();
        }
        IdentifiedTextureView { raw: views[1].raw, identity: ids.next() }
    }

    #[test]
    fn a_swapchain_view_is_made_once_and_released_with_its_images() {
        let images = ResourceIdentityFactory::<vk::Image>::new();
        let (a, b) = (images.next(), images.next());
        let view_of = |texture| SurfaceViewKey {
            texture,
            format: vk::Format::R8G8B8A8_UNORM,
            view_type: vk::ImageViewType::TYPE_2D,
            range: [1, 0, 1, 0, 1],
            usage: vk::ImageUsageFlags::COLOR_ATTACHMENT,
        };
        let made = views(2);
        let mut cache = SurfaceViews::default();
        let mut n = 0;
        for _frame in 0..4 {
            for texture in [a, b] {
                cache
                    .get_or_create::<()>(view_of(texture), || {
                        n += 1;
                        Ok(made[n - 1])
                    })
                    .unwrap();
            }
        }
        assert_eq!(n, 2);
        let gone = cache.release(&[a, b]);
        assert_eq!(gone.len(), 2);
        assert!(cache.drain().is_empty());
    }
}
