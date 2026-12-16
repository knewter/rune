//! Shared backdrop blurs (`BackdropBlur::shared`) drawn: every shared record of the frame pass
//! blurs one copy of the frame, taken where the first is drawn, over the union of their regions,
//! once, and live: the glass follows a backdrop that changes. The planner's own tests are
//! `rune-render`'s `backdrop_blur/plan/batches_shared_tests.rs`.
//!
//! The scenes draw into a target the blur reads itself (`Renderer::set_backdrop_reads_target`),
//! as a phone's sampleable drawable is: no texture is copied, which each test checks.
//!
//! These tests are the drawn form of the two ordering rules on `plan_batches`: the first
//! shared record is a barrier nothing crosses (what was drawn before it is in every card's
//! glass, what was drawn after it is in none), and a card stays under its own words. A change
//! that reorders instances (grouping them by pipeline kind, say) keeps them green.
use bytemuck::Zeroable;

use super::BACKDROP_SHARED_FILL;
use crate::render::{
    BACKDROP_FILTER_PARAM, BackdropFilterDraw, Gpu, Instance, KIND_BACKDROP_BLUR, KIND_EFFECT, NO_CLIP, OFFSCREEN_FORMAT,
    Offscreen, Renderer, pack_u64_f32,
};

fn rect_inst(rect: [f32; 4], fill: [f32; 4]) -> Instance {
    Instance { rect, fill, clip: NO_CLIP, ..Zeroable::zeroed() }
}

fn blur_inst(rect: [f32; 4], sigma: f32, shared: bool) -> Instance {
    Instance {
        rect,
        fill: [if shared { BACKDROP_SHARED_FILL } else { 0.0 }, 0.0, 0.0, 1.0],
        clip: NO_CLIP,
        params: [sigma, KIND_BACKDROP_BLUR, 0.0, 1.0],
        ..Zeroable::zeroed()
    }
}

/// Three cards down a column, each with words drawn over it before the next card: the words
/// lie in the next card's blur region, so ordinary blurs each split the pass.
fn column(shared: bool) -> Vec<Instance> {
    let mut v = vec![
        rect_inst([0.0, 0.0, 160.0, 240.0], [1.0, 0.0, 0.0, 1.0]),
        rect_inst([160.0, 0.0, 160.0, 240.0], [0.0, 0.0, 1.0, 1.0]),
    ];
    for k in 0..3 {
        let y = 10.0 + k as f32 * 76.0;
        v.push(blur_inst([0.0, y, 320.0, 66.0], 8.0, shared));
        v.push(rect_inst([20.0, y + 50.0, 280.0, 14.0], [1.0, 1.0, 1.0, 1.0]));
    }
    v
}

struct Scene<'g> {
    gpu: &'g Gpu,
    renderer: Renderer,
    target: Offscreen,
    text: crate::text::TextSystem,
    size: (u32, u32),
}

impl Scene<'_> {
    fn draw(&mut self, insts: &[Instance]) -> Vec<u8> {
        let (device, queue) = (&self.gpu.device, &self.gpu.queue);
        self.renderer.prepare(device, queue, &mut self.text.atlas, insts, self.size);
        let mut encoder = device.create_command_encoder(&Default::default());
        self.renderer.draw(&mut encoder, &self.target.view, [0.0, 0.0, 0.0, 1.0]);
        self.target.copy(&mut encoder);
        // Through the renderer, as a window submits: only a confirmed blur is kept.
        self.renderer.submit(queue, encoder);
        self.target.read(device)
    }

    /// Whether any blur this scene drew copied a texture.
    fn copied(&self) -> bool {
        self.renderer.backdrops.iter().any(|b| b.last_copy.get().is_some())
    }

    fn px(&self, buf: &[u8], x: u32, y: u32) -> [u8; 4] {
        let i = ((y * self.size.0 + x) * 4) as usize;
        [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
    }
}

fn scene(gpu: &Gpu) -> Scene<'_> {
    let mut s = copying_scene(gpu);
    s.renderer.set_backdrop_reads_target(true);
    s
}

/// A scene whose blurs copy the target at each split, as before the target could be read.
fn copying_scene(gpu: &Gpu) -> Scene<'_> {
    let size = (320u32, 240u32);
    // Attached as a window's renderer is: a detached one cannot see a lost device or an
    // uncaptured error, so it keeps no blur from one frame to the next.
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.attach_gpu(gpu);
    Scene {
        gpu,
        renderer,
        target: Offscreen::new(&gpu.device, size.0, size.1),
        text: crate::text::TextSystem::new(&[], ("Inter", "Inter")),
        size,
    }
}

/// Three shared cards blur one tile once; each card's glass is the backdrop blurred (red into
/// blue across the seam), and the words drawn over one card are not in the next card's glass.
#[test]
fn gpu_shared_cards_blur_the_backdrop_once_and_not_each_others_words() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut s = scene(&gpu);
    let cards = column(true);
    let before = s.renderer.backdrop_blur.as_ref().map_or(0, |b| b.encoded_tiles.load(std::sync::atomic::Ordering::Relaxed));
    let px = s.draw(&cards);
    let bb = s.renderer.backdrop_blur.as_ref().unwrap();
    assert_eq!(bb.batch_count(), 1, "one split for three cards");
    let tiles = bb.encoded_tiles.load(std::sync::atomic::Ordering::Relaxed) - before;
    assert_eq!(tiles, 1, "one tile blurred, not one a card");
    assert!(!s.copied(), "the blur read the target; nothing was copied");
    // At the seam inside the middle card, the glass mixes red and blue.
    let seam = s.px(&px, 160, 100);
    assert!(seam[0] > 60 && seam[2] > 60, "the backdrop blurred across the seam: {seam:?}");
    // Just above the second card's words, inside it: the first card's words (y 60..74) sit
    // within its reach but are not in its glass. An ordinary blur sees them.
    // A card precedes its own words: the first card's words (y 60..74) stand on its glass.
    let words = s.px(&px, 80, 67);
    assert!(words.iter().take(3).all(|c| *c > 240), "the first card's words are over its glass: {words:?}");
    let near = s.px(&px, 80, 88);
    assert!(near[1] < 40, "no white from the card above in the shared glass: {near:?}");
    let plain = s.draw(&column(false));
    let seen = s.px(&plain, 80, 88);
    assert!(seen[1] > near[1], "an ordinary blur sees the words above ({seen:?} vs {near:?})");
}

/// The shared glass is live: a backdrop that changes between two frames (a shader animating
/// under the cards) changes the glass with it, frame by frame.
#[test]
fn gpu_an_animated_backdrop_shows_through_the_shared_glass_changed() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut s = scene(&gpu);
    let frame = |t: f32| {
        let mut v = vec![rect_inst([0.0, 0.0, 320.0, 240.0], [t, 0.2, 1.0 - t, 1.0])];
        v.push(blur_inst([20.0, 60.0, 280.0, 80.0], 8.0, true));
        v.push(rect_inst([40.0, 120.0, 200.0, 10.0], [1.0, 1.0, 1.0, 1.0]));
        v.push(blur_inst([20.0, 150.0, 280.0, 60.0], 8.0, true));
        v
    };
    let reused = |s: &Scene<'_>| {
        s.renderer.backdrop_blur.as_ref().map_or(0, |b| b.reused_shared.load(std::sync::atomic::Ordering::Relaxed))
    };
    let a = s.draw(&frame(0.0));
    let b = s.draw(&frame(1.0));
    assert_eq!(reused(&s), 0, "a backdrop that changed is copied and blurred again, never reused");
    for (x, y) in [(160, 80), (160, 180)] {
        let (pa, pb) = (s.px(&a, x, y), s.px(&b, x, y));
        assert!(pa[2] > 200 && pa[0] < 30, "frame one's glass is the blue backdrop: {pa:?}");
        assert!(pb[0] > 200 && pb[2] < 30, "frame two's glass is the red backdrop: {pb:?}");
    }
}

/// Cards scrolling over a still backdrop: the frame after the first blurs nothing. The pyramid
/// the first frame made is sampled again, and the glass is what a fresh renderer draws.
#[test]
fn gpu_a_still_backdrop_is_blurred_once_while_the_cards_scroll_over_it() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut s = scene(&gpu);
    let counts = |s: &Scene<'_>| {
        let b = s.renderer.backdrop_blur.as_ref().unwrap();
        (
            b.encoded_tiles.load(std::sync::atomic::Ordering::Relaxed),
            b.reused_shared.load(std::sync::atomic::Ordering::Relaxed),
        )
    };
    let scrolled = |dy: f32| {
        let mut v = column(true);
        for i in v.iter_mut().skip(2) { i.rect[1] -= dy; }
        v
    };
    s.draw(&scrolled(0.0));
    let (tiles, reused) = counts(&s);
    for dy in [3.0, 7.0, 12.0] {
        let px = s.draw(&scrolled(dy));
        assert_eq!(counts(&s).0, tiles, "no blur while only the cards move ({dy} px)");
        let mut fresh = scene(&gpu);
        assert_eq!(px, fresh.draw(&scrolled(dy)), "the kept glass is the glass a fresh frame draws ({dy} px)");
    }
    assert_eq!(counts(&s).1, reused + 3, "three frames drew from the kept pyramid");
    assert!(!s.copied(), "nothing was copied");
    // The backdrop under the cards changes: blurred again.
    let mut moved = scrolled(12.0);
    moved[1].fill = [0.0, 1.0, 0.0, 1.0];
    s.draw(&moved);
    assert_eq!(counts(&s).0, tiles + 1, "a changed backdrop is blurred again");
}

/// An effect slot under the cards (a shader's grid over the wallpaper) keeps their tile only on
/// its compositor's word (`Renderer::set_effect_generation`): with none it is blurred again each
/// frame; while the generation holds (a grid at rest, a kept still, motion reduced) the cards
/// scroll over the one tile; a new generation (the grid moved) blurs it again.
#[test]
fn gpu_an_effect_under_the_cards_lets_their_tile_be_kept_only_while_it_is_still() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut s = scene(&gpu);
    let tiles = |s: &Scene<'_>| s.renderer.backdrop_blur.as_ref().map_or(0, |b| b.encoded_tiles.load(std::sync::atomic::Ordering::Relaxed));
    let scrolled = |dy: f32| {
        let mut v = column(true);
        let effect = Instance {
            rect: [0.0, 0.0, 320.0, 240.0],
            fill: [0.0, 0.0, 0.0, 1.0],
            clip: NO_CLIP,
            border: [7.0, 0.0, 0.0, 0.0],
            params: [0.0, KIND_EFFECT, 0.0, 1.0],
            ..Zeroable::zeroed()
        };
        v.insert(2, effect);
        for i in v.iter_mut().skip(3) { i.rect[1] -= dy; }
        v
    };
    s.draw(&scrolled(0.0));
    let first = tiles(&s);
    s.draw(&scrolled(3.0));
    assert_eq!(tiles(&s), first + 1, "an effect that gave no word is blurred again");
    s.renderer.set_effect_generation(Some(1));
    s.draw(&scrolled(5.0));
    let still = tiles(&s);
    for dy in [7.0, 9.0] {
        s.draw(&scrolled(dy));
        assert_eq!(tiles(&s), still, "a still effect's tile is kept while the cards scroll ({dy} px)");
    }
    s.renderer.set_effect_generation(Some(2));
    s.draw(&scrolled(11.0));
    assert_eq!(tiles(&s), still + 1, "an effect that moved is blurred again");
    assert!(!s.copied(), "nothing was copied");
}

/// A page bar's own glass, over the cards, blurs what was drawn beneath it: the rows passing
/// under it smear through it. It is a second split after the cards' one, its own chain; neither
/// copies. While the cards' backdrop is still, their kept tile survives the bar's blur (laid
/// below it, the pyramid loaded rather than cleared), and every frame is what a fresh one draws.
#[test]
fn gpu_a_bar_over_the_rows_blurs_them_and_keeps_the_cards_still_glass() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut s = scene(&gpu);
    let counts = |s: &Scene<'_>| {
        let b = s.renderer.backdrop_blur.as_ref().unwrap();
        (
            b.encoded_tiles.load(std::sync::atomic::Ordering::Relaxed),
            b.reused_shared.load(std::sync::atomic::Ordering::Relaxed),
        )
    };
    let scrolled = |dy: f32, row: bool| {
        let mut v = column(true);
        for i in v.iter_mut().skip(2) { i.rect[1] -= dy; }
        if row {
            // A row of words passing under the bar, drawn after the cards.
            v.push(rect_inst([40.0, 14.0, 240.0, 8.0], [1.0, 1.0, 1.0, 1.0]));
        }
        v.push(blur_inst([0.0, 0.0, 320.0, 30.0], 8.0, false));
        v
    };
    let bare = s.draw(&scrolled(0.0, false));
    let (tiles, reused) = counts(&s);
    for (k, dy) in [3.0, 7.0, 12.0].into_iter().enumerate() {
        let px = s.draw(&scrolled(dy, true));
        let (now_tiles, now_reused) = counts(&s);
        assert_eq!(now_tiles, tiles + k as u64 + 1, "only the bar is blurred again ({dy} px)");
        assert_eq!(now_reused, reused + k as u64 + 1, "the cards drew from the kept pyramid ({dy} px)");
        let mut fresh = scene(&gpu);
        assert_eq!(px, fresh.draw(&scrolled(dy, true)), "the glass a fresh frame draws ({dy} px)");
        // Beside the row, inside the bar: the row's white is in the bar's glass.
        let (with, without) = (s.px(&px, 160, 26), s.px(&bare, 160, 26));
        assert!(with[1] > without[1] + 20, "the row smears through the bar ({with:?} vs {without:?})");
    }
    assert!(!s.copied(), "neither the cards nor the bar copied a texture");
}

/// A bar blurred again every frame while the cards' tile is kept is blurred into a pyramid of
/// its own, sized to it and cleared: none of its passes loads or stores the levels holding the
/// kept tile. Laid below the cards' tile in one pyramid, the page bar's eleven passes each loaded
/// and stored a 576 by 2496 level on the Pixel 10, against master's 576 by 256, cleared (a
/// logged scroll, 16 December 2026).
#[test]
fn gpu_a_bar_blurred_beside_kept_cards_clears_a_pyramid_of_its_own() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut s = scene(&gpu);
    let scrolled = |dy: f32| {
        let mut v = column(true);
        for i in v.iter_mut().skip(2) { i.rect[1] -= dy; }
        v.push(rect_inst([40.0, 14.0, 240.0, 8.0], [1.0, 1.0, 1.0, 1.0]));
        v.push(blur_inst([0.0, 0.0, 320.0, 30.0], 8.0, false));
        v
    };
    let take = |s: &Scene<'_>| {
        std::mem::take(&mut *s.renderer.backdrop_blur.as_ref().unwrap().encode_log.lock().unwrap())
    };
    s.draw(&scrolled(0.0));
    take(&s);
    for dy in [3.0, 7.0, 12.0] {
        s.draw(&scrolled(dy));
        let b = s.renderer.backdrop_blur.as_ref().unwrap();
        let kept = b.shared_cache.lock().unwrap().expect("the cards' tile is kept").generation;
        let log = take(&s);
        let [bar] = log[..] else { panic!("only the bar is blurred again ({dy} px): {log:?}") };
        assert!(!bar.shared, "the bar is the batch blurred again ({dy} px): {bar:?}");
        assert_ne!(bar.generation, kept, "the bar is blurred beside the kept tile, not over its levels ({dy} px)");
        assert!(!bar.loaded, "the bar's passes clear its pyramid, not load it ({dy} px)");
        let tile = b.records.iter().find(|r| !r.shared).unwrap().tile_size;
        assert!(
            bar.size[0] <= 2 * tile[0] && bar.size[1] <= 2 * tile[1],
            "the bar's pyramid {:?} is sized to the bar's tile {tile:?} ({dy} px)",
            bar.size,
        );
    }
    assert!(!s.copied(), "neither the cards nor the bar copied a texture");
}

/// A bar whose glass is colour-filtered, blurred again every frame beside the cards' kept tile,
/// still takes the layout before side pyramids: its tile is laid beside the kept one in the
/// same pyramid and its passes load the levels they draw into, since the filter's composite
/// reads that pyramid's finest level. It draws the glass a fresh frame draws, filtered, and the
/// cards still draw from their kept tile. Moving it to a pyramid of its own must move its
/// filter's read with it: this test fails first on either half.
#[test]
#[ignore = "red: beside shared cards the bar's grey filter is not drawn (60,6 reads [114, 69, 69], the bar alone reads grey); the layout half passes"]
fn gpu_a_colour_filtered_bar_beside_kept_cards_keeps_the_shared_layout_and_its_filter() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let grey = crate::ColorMatrix::grayscale(1.0);
    let scrolled = |dy: f32| {
        let mut v = column(true);
        for i in v.iter_mut().skip(2) { i.rect[1] -= dy; }
        v.push(rect_inst([40.0, 14.0, 240.0, 8.0], [1.0, 1.0, 1.0, 1.0]));
        let mut bar = blur_inst([0.0, 0.0, 320.0, 30.0], 8.0, false);
        let draw = BackdropFilterDraw::new(v.len() as u32, grey);
        bar.params[2] = BACKDROP_FILTER_PARAM;
        bar.uv = pack_u64_f32(draw.state_hash);
        v.push(bar);
        (v, draw)
    };
    let frame = |s: &mut Scene<'_>, dy: f32| {
        let (v, draw) = scrolled(dy);
        s.renderer.set_backdrop_filters(&[draw]);
        s.draw(&v)
    };
    let take = |s: &Scene<'_>| {
        std::mem::take(&mut *s.renderer.backdrop_blur.as_ref().unwrap().encode_log.lock().unwrap())
    };
    let reused = |s: &Scene<'_>| {
        s.renderer.backdrop_blur.as_ref().unwrap().reused_shared.load(std::sync::atomic::Ordering::Relaxed)
    };
    let mut s = scene(&gpu);
    frame(&mut s, 0.0);
    take(&s);
    for dy in [3.0, 7.0, 12.0] {
        let before = reused(&s);
        let px = frame(&mut s, dy);
        assert_eq!(reused(&s), before + 1, "the cards drew from their kept tile ({dy} px)");
        let b = s.renderer.backdrop_blur.as_ref().unwrap();
        let kept = b.shared_cache.lock().unwrap().expect("the cards' tile is kept").generation;
        let log = take(&s);
        let [bar] = log[..] else { panic!("only the bar is blurred again ({dy} px): {log:?}") };
        assert!(!bar.shared, "the bar is the batch blurred again ({dy} px): {bar:?}");
        assert_eq!(bar.generation, kept, "the filtered bar is laid in the kept tile's pyramid ({dy} px)");
        assert!(bar.loaded, "its passes load the levels they share with the kept tile ({dy} px)");
        let mut fresh = scene(&gpu);
        assert_eq!(px, frame(&mut fresh, dy), "the glass a fresh frame draws ({dy} px)");
        // Inside the bar over the red half: the grey filter leaves no red cast.
        let [r, g, bl, _] = s.px(&px, 60, 6);
        assert!(r.abs_diff(g) <= 3 && g.abs_diff(bl) <= 3, "the bar's glass is grey ({dy} px): {:?}", [r, g, bl]);
    }
    assert!(!s.copied(), "neither the cards nor the bar copied a texture");
}

/// Reading the target draws the same glass as copying it did.
#[test]
fn gpu_glass_read_from_the_target_is_the_glass_a_copy_gave() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut insts = column(true);
    insts.push(rect_inst([40.0, 14.0, 240.0, 8.0], [1.0, 1.0, 1.0, 1.0]));
    insts.push(blur_inst([0.0, 0.0, 320.0, 30.0], 8.0, false));
    let mut read = scene(&gpu);
    let mut copying = copying_scene(&gpu);
    let (a, b) = (read.draw(&insts), copying.draw(&insts));
    assert!(copying.copied() && !read.copied(), "one copied, one read the target");
    let worst = a.iter().zip(&b).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0);
    assert!(worst <= 1, "the same glass either way (worst channel {worst})");
}

/// The four-pass chain (`Renderer::set_backdrop_gauss`) draws a wide blur in four passes where
/// the dual filter takes nine or eleven, and draws nearly the same glass: over bars of red and
/// blue, a bar's glass (sigma 63 px, the page bar's) and a card's (31.5 px) are within a few
/// levels of the dual filter's on average and nowhere far from it. Neither copies.
#[test]
fn gpu_the_four_pass_chain_draws_the_dual_filters_glass_in_four_passes() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let backdrop = |sigma: f32| {
        let mut v: Vec<Instance> = (0..8)
            .map(|k| {
                let fill = if k % 2 == 0 { [1.0, 0.1, 0.1, 1.0] } else { [0.1, 0.2, 1.0, 1.0] };
                rect_inst([k as f32 * 40.0, 0.0, 40.0, 240.0], fill)
            })
            .collect();
        v.push(blur_inst([0.0, 40.0, 320.0, 160.0], sigma, true));
        v
    };
    let passes = |s: &Scene<'_>| {
        s.renderer.backdrop_blur.as_ref().map_or(0, |b| b.encoded_passes.load(std::sync::atomic::Ordering::Relaxed))
    };
    for sigma in [63.0_f32, 31.5] {
        let mut dual = scene(&gpu);
        let a = dual.draw(&backdrop(sigma));
        let mut gauss = scene(&gpu);
        gauss.renderer.set_backdrop_gauss(true);
        let b = gauss.draw(&backdrop(sigma));
        let (dual_passes, gauss_passes) = (passes(&dual), passes(&gauss));
        assert_eq!(gauss_passes, 4, "four passes at sigma {sigma}");
        assert!(dual_passes > 4, "the dual filter takes more: {dual_passes}");
        let (mut sum, mut worst, mut n) = (0u64, 0u8, 0u64);
        for y in 50..190 {
            for x in 10..310 {
                let (pa, pb) = (dual.px(&a, x, y), gauss.px(&b, x, y));
                for c in 0..3 {
                    let d = pa[c].abs_diff(pb[c]);
                    sum += u64::from(d);
                    worst = worst.max(d);
                }
                n += 3;
            }
        }
        let mean = sum as f64 / n as f64;
        eprintln!("sigma {sigma}: dual {dual_passes} passes, gauss 4; mean difference {mean:.2}, worst {worst}");
        assert!(mean < 6.0 && worst < 40, "the chains draw nearly the same glass at sigma {sigma}: mean {mean:.2}, worst {worst}");
        assert!(!dual.copied() && !gauss.copied(), "nothing was copied");
    }
}

/// A frame with no shared backdrop -- a page leaving in a fade, whose glass is blurred in its
/// layer at the pyramid's origin -- blurs over the tile the cards kept, so the cards drawn again
/// over the same picture blur it again, not the tile another frame overwrote (15 December 2026,
/// the phone: back from a chat, its cards cleared, then stayed black).
#[test]
fn gpu_a_frame_without_the_cards_does_not_leave_them_a_tile_it_blurred_over() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut s = scene(&gpu);
    let between = vec![
        rect_inst([0.0, 0.0, 320.0, 240.0], [0.0, 1.0, 0.0, 1.0]),
        blur_inst([0.0, 10.0, 320.0, 66.0], 8.0, false),
        rect_inst([20.0, 60.0, 280.0, 14.0], [1.0, 1.0, 1.0, 1.0]),
        blur_inst([0.0, 40.0, 320.0, 66.0], 8.0, false),
    ];
    s.draw(&column(true));
    s.draw(&column(true));
    s.draw(&between);
    let px = s.draw(&column(true));
    let mut fresh = scene(&gpu);
    assert_eq!(px, fresh.draw(&column(true)), "the cards' glass is a fresh frame's, not the tile blurred over");
}

#[path = "backdrop_blur_own_tests.rs"]
mod own;
