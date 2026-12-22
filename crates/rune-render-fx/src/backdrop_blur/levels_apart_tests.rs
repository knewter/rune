//! On GL no pass of the blur pyramid samples the texture it draws into ([`super::levels_apart`]):
//! Android Chrome's WebGL2 refuses such a draw whatever the mip level, and the glass went flat.

#[allow(unused_imports)]
use crate::RendererFxAccessExt as _;
use bytemuck::Zeroable;

use super::{MIPS, levels_apart};
use rune_text::Atlas;
use crate::{Instance, KIND_BACKDROP_BLUR, KIND_RECT, NO_CLIP, OFFSCREEN_FORMAT, Renderer};

fn test_gpu() -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
    let mut desc = rune_gpu::InstanceDescriptor::new_without_display_handle();
    #[cfg(target_os = "windows")]
    {
        desc.backends = rune_gpu::Backends::DX12;
    }
    desc.flags &= !rune_gpu::InstanceFlags::VALIDATION_INDIRECT_CALL;
    let instance = rune_gpu::Instance::new(desc);
    let pick = match rune_gpu::pick::pick(&instance, None, false) {
        Ok(pick) => pick,
        Err(err) => {
            rune_gpu::skip_test_without_gpu(&err);
            return None;
        }
    };
    let limits = rune_gpu::Limits::downlevel_defaults()
        .using_resolution(pick.adapter.limits())
        .using_alignment(pick.adapter.limits());
    rune_core::task::block_on(pick.adapter.request_device(&rune_gpu::DeviceDescriptor {
        label: Some("rune-render-levels-apart-test"),
        required_features: rune_gpu::backend::free_features(&pick.adapter),
        required_limits: limits,
        ..Default::default()
    }))
    .ok()
}

fn instance(rect: [f32; 4], fill: [f32; 4], params: [f32; 4]) -> Instance {
    Instance { rect, fill, params, clip: NO_CLIP, ..Zeroable::zeroed() }
}

#[test]
fn levels_are_apart_on_gl_alone() {
    assert!(levels_apart(rune_gpu::Backend::Gl));
    for backend in [rune_gpu::Backend::Vulkan, rune_gpu::Backend::Metal, rune_gpu::Backend::Dx12, rune_gpu::Backend::BrowserWebGpu, rune_gpu::Backend::Noop] {
        assert!(!levels_apart(backend), "{backend:?} keeps one texture a chain");
    }
}

#[test]
fn a_gl_pyramid_never_samples_the_texture_a_pass_draws_into() {
    let Some((device, queue)) = test_gpu() else { return };
    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    let mut atlas = Atlas::new();
    let frame = [
        instance([0.0, 0.0, 256.0, 256.0], [0.2, 0.4, 0.8, 1.0], [0.0, KIND_RECT, 0.0, 1.0]),
        instance([16.0, 16.0, 160.0, 96.0], [0.0; 4], [8.0, KIND_BACKDROP_BLUR, 0.0, 1.0]),
    ];
    renderer.prepare(&device, &queue, &mut atlas, &frame, (256, 256));
    let blur = renderer.backdrop_blur_fx().expect("backdrop blur allocated");
    let size = [256, 128];
    let pyramid = blur.build_pyramid_with(&device, size, levels_apart(rune_gpu::Backend::Gl));
    let (down, up) = (&pyramid.down, &pyramid.up);
    assert_eq!((down.len(), up.len()), (MIPS as usize, (MIPS - 1).max(1) as usize));
    // The down pass into level m reads level m - 1.
    for m in 1..down.len() {
        assert!(down[m].texture() != down[m - 1].texture(), "the down pass into level {m} samples the texture it draws into");
    }
    // The up pass into level m reads down levels m + 1 and m, or up level m + 1.
    for m in 0..up.len() {
        let target = up[m].texture();
        for read in [down.get(m + 1), down.get(m), up.get(m + 1)].into_iter().flatten() {
            assert!(read.texture() != target, "the up pass into level {m} samples the texture it draws into");
        }
    }
    // The four-pass chain: across from down level 1 into up level 1, and back.
    assert!(down[1].texture() != up[1].texture());
    // Each level its own size, as the mip it was.
    for (m, level) in down.iter().enumerate() {
        let t = level.texture();
        assert_eq!([t.width(), t.height()], size.map(|s| (s >> m).max(1)), "down level {m} keeps its size");
    }
}
