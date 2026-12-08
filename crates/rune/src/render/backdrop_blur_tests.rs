use super::{SIGMAS, levels};

#[test]
fn levels_cover_the_range_continuously() {
    let top = SIGMAS.len() - 1;
    assert_eq!(levels(0.0, top), (1, 0.0));
    assert_eq!(levels(SIGMAS[top] * 4.0, top), (top, 1.0));
    let mut last = 0.0;
    for k in 1..400 {
        let sigma = k as f32 * 0.5;
        let (n, share) = levels(sigma, top);
        let (a, b) = (SIGMAS[n - 1], SIGMAS[n]);
        let got = (a * a + share * (b * b - a * a)).sqrt();
        assert!((got - sigma.clamp(SIGMAS[0], SIGMAS[top])).abs() < 1e-3, "sigma {sigma}: {got}");
        assert!(got >= last);
        last = got;
    }
}

use super::{Placed, groups};
use crate::render::{Gpu, Instance, KIND_BACKDROP_BLUR, KIND_LAYER, NO_CLIP, OFFSCREEN_FORMAT, Offscreen, Renderer};

fn drawn_at(rect: [f32; 4]) -> Instance {
    Instance { rect, fill: [1.0; 4], clip: NO_CLIP, ..bytemuck::Zeroable::zeroed() }
}

fn record(rect: [f32; 4], sigma: f32) -> Instance {
    let mut i = drawn_at(rect);
    i.params = [sigma, KIND_BACKDROP_BLUR, 0.0, 1.0];
    i
}

fn placed(at: u32, region: [f32; 4], levels: usize) -> Placed {
    Placed { at, region, levels }
}

#[test]
fn records_far_apart_with_nothing_between_share_one_blur() {
    // A header and a composer: nothing drawn between them lands under the composer.
    let instances = [drawn_at([0.0, 0.0, 400.0, 800.0]), record([0.0, 0.0, 400.0, 60.0], 8.0), drawn_at([10.0, 10.0, 20.0, 20.0]), record([0.0, 740.0, 400.0, 60.0], 8.0)];
    let p = [placed(1, [0.0, 0.0, 400.0, 86.0], 2), placed(3, [0.0, 714.0, 400.0, 800.0], 2)];
    assert_eq!(groups(&p, &instances), [(0, 2)]);
}

#[test]
fn a_record_over_what_was_drawn_after_the_first_blurs_on_its_own() {
    // A row drawn after the header sits under the composer: the header's copy predates it.
    let instances = [drawn_at([0.0, 0.0, 400.0, 800.0]), record([0.0, 0.0, 400.0, 60.0], 8.0), drawn_at([0.0, 750.0, 400.0, 20.0]), record([0.0, 740.0, 400.0, 60.0], 8.0)];
    let p = [placed(1, [0.0, 0.0, 400.0, 86.0], 2), placed(3, [0.0, 714.0, 400.0, 800.0], 2)];
    assert_eq!(groups(&p, &instances), [(0, 1), (1, 2)]);
}

#[test]
fn overlapping_regions_or_a_layer_between_blur_apart() {
    let mut instances = vec![drawn_at([0.0, 0.0, 400.0, 800.0]), record([0.0, 0.0, 400.0, 60.0], 8.0), drawn_at([0.0, 0.0, 1.0, 1.0]), record([0.0, 100.0, 400.0, 60.0], 8.0)];
    // 100 pt apart is inside a level-4 pyramid's reach.
    let near = [placed(1, [0.0, 0.0, 400.0, 86.0], 4), placed(3, [0.0, 90.0, 400.0, 186.0], 4)];
    assert_eq!(groups(&near, &instances), [(0, 1), (1, 2)]);
    let far = [placed(1, [0.0, 0.0, 400.0, 86.0], 2), placed(3, [0.0, 600.0, 400.0, 700.0], 2)];
    assert_eq!(groups(&far, &instances), [(0, 2)]);
    instances[2].params[1] = KIND_LAYER;
    assert_eq!(groups(&far, &instances), [(0, 1), (1, 2)]);
}

#[test]
fn two_frosted_bars_run_one_pyramid_and_split_the_frame_once() {
    let gpu = Gpu::headless();
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let ground = drawn_at([0.0, 0.0, 200.0, 400.0]);
    let (top, bottom) = (record([0.0, 0.0, 200.0, 40.0], 8.0), record([0.0, 360.0, 200.0, 40.0], 8.0));
    let mut passes = |instances: &[Instance]| {
        let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
        renderer.prepare(device, queue, &mut text.atlas, instances, (200, 400));
        let target = Offscreen::new(device, 200, 400);
        let mut encoder = device.create_command_encoder(&Default::default());
        renderer.draw(&mut encoder, &target.view, [0.0, 0.0, 0.0, 1.0]);
        queue.submit([encoder.finish()]);
        renderer.backdrop_blur.as_ref().unwrap().passes.get()
    };
    let one = passes(&[ground, top]);
    let two = passes(&[ground, top, bottom]);
    assert!(one > 0);
    assert_eq!(two, one, "the second bar's blur rides on the first's passes");
}

/// A header and a composer share one pyramid stacked one under the other, not one as tall as
/// the window between them, and blur exactly as they did placed where they sit in the window.
#[test]
fn a_group_stacks_its_members_in_a_smaller_pyramid_that_blurs_the_same() {
    let gpu = Gpu::headless();
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let (w, h) = (200u32, 800u32);
    // Stripes, so a blur shows: what is under the bars changes along the window.
    let mut instances: Vec<Instance> = (0..40).map(|k| {
        let mut i = drawn_at([0.0, k as f32 * 20.0, 200.0, 10.0]);
        i.fill = [(k % 3) as f32 / 2.0, (k % 5) as f32 / 4.0, 1.0, 1.0];
        i
    }).collect();
    instances.insert(0, { let mut i = drawn_at([0.0, 0.0, 200.0, 800.0]); i.fill = [0.1, 0.2, 0.3, 1.0]; i });
    let plain = instances.clone();
    instances.extend([record([0.0, 0.0, 200.0, 60.0], 12.0), record([0.0, 720.0, 200.0, 80.0], 12.0)]);
    let mut draw = |instances: &[Instance], packed: bool| {
        super::PACKED.set(packed);
        let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
        renderer.prepare(device, queue, &mut text.atlas, instances, (w, h));
        let target = Offscreen::new(device, w, h);
        let mut encoder = device.create_command_encoder(&Default::default());
        renderer.draw(&mut encoder, &target.view, [0.0, 0.0, 0.0, 1.0]);
        target.copy(&mut encoder);
        queue.submit([encoder.finish()]);
        let size = renderer.backdrop_blur.as_ref().and_then(|b| b.pyramid.as_ref()).map_or([0, 0], |p| p.size);
        super::PACKED.set(true);
        (target.read(device), size)
    };
    let (stacked, small) = draw(&instances, true);
    let (placed, tall) = draw(&instances, false);
    let (bare, _) = draw(&plain, true);
    let off = |a: &[u8], b: &[u8]| a.iter().zip(b).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0);
    assert!(off(&stacked, &placed) <= 1, "stacked members blur as they did in place: {}", off(&stacked, &placed));
    assert!(off(&stacked, &bare) > 8, "the bars blur what is under them");
    assert!(small[1] * 2 < tall[1], "the pyramid holds the two bars, not the window between them: {small:?} vs {tall:?}");
}

/// A blur the window's height (a drawer) grows the pyramid; once only a bar is left, it is made
/// again at the bar's size after `SHRINK_AFTER` frames rather than kept for good.
#[test]
fn a_pyramid_grown_for_a_tall_blur_shrinks_back_after_it_goes() {
    let gpu = Gpu::headless();
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let (w, h) = (200u32, 800u32);
    let ground = drawn_at([0.0, 0.0, 200.0, 800.0]);
    let drawer = [ground, record([0.0, 0.0, 160.0, 800.0], 12.0)];
    let bar = [ground, record([0.0, 0.0, 200.0, 60.0], 12.0)];
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut frame = |instances: &[Instance]| {
        renderer.prepare(device, queue, &mut text.atlas, instances, (w, h));
        renderer.backdrop_blur.as_ref().and_then(|b| b.pyramid.as_ref()).map_or([0, 0], |p| p.size)
    };
    let tall = frame(&drawer);
    let mut sizes = Vec::new();
    for _ in 0..super::SHRINK_AFTER {
        sizes.push(frame(&bar));
    }
    assert!(sizes[..sizes.len() - 1].iter().all(|s| *s == tall), "a moment without the drawer keeps its pyramid: {sizes:?}");
    let small = *sizes.last().unwrap();
    assert!(small[1] * 4 <= tall[1], "the bar's pyramid is made again at its size: {small:?} from {tall:?}");
    assert_eq!(frame(&drawer), tall, "the drawer grows it again");
}
