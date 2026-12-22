//! An own (unshared) blur over a frame at rest -- a composer's glass over the cards and words
//! of a transcript that is not moving -- keeps its tile: the frame after the first blurs nothing
//! for it and draws the glass a fresh frame draws. Anything drawn under it that changes (words,
//! the cards' backdrop, a shader frame on the compositor's word) blurs it again, so the glass
//! still blurs a shader behind it.
use bytemuck::Zeroable;

use super::*;

fn counts(s: &Scene<'_>) -> (u64, u64) {
    let b = s.renderer.backdrop_blur.blur_ref().unwrap();
    (b.encoded_tiles.load(std::sync::atomic::Ordering::Relaxed), b.reused_own.load(std::sync::atomic::Ordering::Relaxed))
}

/// The cards, a shader under them, and a composer's own glass over the foot of the column.
fn with_composer(cards: bool, words: [f32; 4]) -> Vec<Instance> {
    let mut v = if cards { column(true) } else { column(true)[..2].to_vec() };
    let effect = Instance {
        rect: [0.0, 0.0, 320.0, 240.0],
        fill: [0.0, 0.0, 0.0, 1.0],
        clip: NO_CLIP,
        border: [7.0, 0.0, 0.0, 0.0],
        params: [0.0, KIND_EFFECT, 0.0, 1.0],
        ..Zeroable::zeroed()
    };
    v.insert(2, effect);
    // Words passing under the composer, drawn after the cards.
    v.push(rect_inst([40.0, 196.0, 240.0, 8.0], words));
    v.push(blur_inst([0.0, 180.0, 320.0, 60.0], 8.0, false));
    v
}

/// Over a still frame the composer's glass is blurred once: the second frame draws it from the
/// kept pyramid, with or without cards above it, and it is the glass a fresh frame draws.
#[test]
fn gpu_an_own_blur_over_a_still_frame_is_blurred_once() {
    let Some(gpu) = Gpu::test_headless() else { return };
    for cards in [true, false] {
        let mut s = scene(&gpu);
        s.renderer.set_effect_generation(Some(1));
        let white = [1.0, 1.0, 1.0, 1.0];
        s.draw(&with_composer(cards, white));
        let (tiles, reused) = counts(&s);
        for k in 1..=2u64 {
            let px = s.draw(&with_composer(cards, white));
            assert_eq!(counts(&s), (tiles, reused + k), "nothing blurred at rest, frame {k} (cards {cards})");
            let mut fresh = scene(&gpu);
            fresh.renderer.set_effect_generation(Some(1));
            assert_eq!(px, fresh.draw(&with_composer(cards, white)), "the kept glass is a fresh frame's (cards {cards})");
        }
        assert!(!s.copied(), "nothing was copied");
    }
}

/// What changes under the composer's glass blurs it again: words moving under it, and a shader
/// frame (a new compositor generation, or none given) under the cards and the composer both.
#[test]
fn gpu_an_own_blur_is_blurred_again_when_what_lies_under_it_changes() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut s = scene(&gpu);
    s.renderer.set_effect_generation(Some(1));
    let white = [1.0, 1.0, 1.0, 1.0];
    s.draw(&with_composer(true, white));
    s.draw(&with_composer(true, white));
    let (tiles, reused) = counts(&s);
    let green = [0.0, 1.0, 0.0, 1.0];
    let px = s.draw(&with_composer(true, green));
    assert_eq!(counts(&s), (tiles + 1, reused), "words that changed under it are blurred again");
    let mut fresh = scene(&gpu);
    fresh.renderer.set_effect_generation(Some(1));
    assert_eq!(px, fresh.draw(&with_composer(true, green)), "the glass shows what changed");
    let (tiles, reused) = counts(&s);
    s.renderer.set_effect_generation(Some(2));
    s.draw(&with_composer(true, green));
    assert_eq!(counts(&s), (tiles + 2, reused), "a new shader frame blurs the cards' tile and the composer's again");
    let (tiles, reused) = counts(&s);
    s.renderer.set_effect_generation(None);
    s.draw(&with_composer(true, green));
    s.draw(&with_composer(true, green));
    assert_eq!(counts(&s), (tiles + 4, reused), "a shader with no word is blurred every frame");
}

/// The keys of what lies under the blurs are hashed eight bytes a step. A scrolling
/// transcript's frame keys every instance under the composer again; at two multiplies a four-byte
/// word (`damaged::hash_instances`) that was about a tenth of a millisecond of each frame on the
/// Pixel 10 (simpleperf, 16 December 2026), where eight bytes a step was a quarter of that.
#[test]
fn gpu_a_frames_keys_take_a_step_per_eight_bytes() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut s = scene(&gpu);
    s.renderer.set_effect_generation(Some(1));
    let mut frame = with_composer(true, [1.0, 1.0, 1.0, 1.0]);
    // Words passing under the composer, as a transcript's lines are: many instances keyed.
    let at = frame.len() - 1;
    for i in 0..400 {
        frame.insert(at, rect_inst([8.0 + (i % 20) as f32 * 14.0, 10.0 + (i / 20) as f32 * 10.0, 10.0, 6.0], [0.9, 0.9, 0.9, 1.0]));
    }
    // The first frame makes the blur; the second is a scrolling frame's.
    s.draw(&frame);
    let before = s_steps(&s);
    s.draw(&frame);
    let took = s_steps(&s) - before;
    // Both keys together cover at most the whole frame once and the few instances before the
    // first card once more.
    let bytes = (frame.len() as u64 + 8) * std::mem::size_of::<Instance>() as u64;
    assert!(took > 0, "the frame was keyed");
    assert!(took <= bytes / 8, "{took} steps keying {} instances ({bytes} bytes)", frame.len());
}

fn s_steps(s: &Scene<'_>) -> u64 {
    s.renderer.backdrop_blur.blur_ref().map_or(0, |b| b.key_steps.load(std::sync::atomic::Ordering::Relaxed))
}
