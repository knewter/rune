//! `TextQuads` under a scaled subtree at rest (`tk == raster != 1`), as a window drawn at a
//! compact density draws every text: a whole-pixel scroll translates the cached quads, and they
//! match a fresh emission bit for bit.

use crate::runtime::paint::PaintSlotExt as _;
use super::fractional_tests::assert_instances_draw_bits_eq;
use crate::{Color, Cx, El, Env, FontSmoothing, Runtime, ScrollSpec, Span, TextStyle, col, rich};

fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

const ZOOM: f32 = 0.86;

fn transcript(lines: &usize, _: &mut Cx<usize>) -> El {
    // One text per paragraph, as a chat transcript paints one per message: a paragraph wholly in
    // view keeps its key across a scroll, so its cached quads translate.
    let paragraphs = (0..*lines).map(|i| {
        let body = format!("Paragraph {i} of a reply the agent wrote.");
        let spans = vec![Span {
            color: Some(rgb(0.85, 0.45, 0.25)),
            ..Span::new(0, 9)
        }];
        rich(body, spans)
            .w(360.0)
            .pl(6.3)
            .pt(4.3)
            .font(TextStyle {
                line_height: 19.0,
                ..TextStyle::new(14.0, 400.0)
            })
            .key(format!("p{i}"))
    });
    col().w_full().h_full().origin(0.0, 0.0).scale(ZOOM).child(
        col()
            .key("vp")
            .w(380.0)
            .h(220.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .children(paragraphs),
    )
}

#[test]
fn text_at_rest_under_a_scale_translates_cached_quads_across_whole_pixel_scrolls() {
    for mode in [FontSmoothing::WindfoilChromium, FontSmoothing::On] {
        for scale in [2.625f32, 2.0, 1.5] {
            let mut cached =
                Runtime::new(40usize, transcript, (440.0, 300.0), Env::new(true, scale));
            let mut uncached =
                Runtime::new(40usize, transcript, (440.0, 300.0), Env::new(true, scale));
            cached.set_font_smoothing(mode);
            uncached.set_font_smoothing(mode);
            uncached.paint.text_quads.or_insert().set_limits(0, 0);
            for r in [&mut cached, &mut uncached] {
                for _ in 0..20 {
                    if !r.frame(1.0 / 120.0) {
                        break;
                    }
                }
            }
            assert_instances_draw_bits_eq(
                &cached,
                &uncached,
                &format!("{mode:?} scale={scale} initial"),
            );
            let mut hits = 0u64;
            // Whole device pixels on screen: the scroll offset (in the subtree's points) times the
            // zoom times the window scale.
            for (step, px) in [-7.0f32, -23.0, -1.0, -40.0, -13.0, 9.0, -31.0, -2.0]
                .into_iter()
                .enumerate()
            {
                let before = cached.paint.quads_copied();
                for r in [&mut cached, &mut uncached] {
                    r.wheel(100.0, 60.0, px / (scale * ZOOM));
                    r.paint.keep.or_insert().off_once = true;
                    r.frame(1.0 / 120.0);
                }
                hits += cached.paint.quads_copied() - before;
                assert_instances_draw_bits_eq(
                    &cached,
                    &uncached,
                    &format!("{mode:?} scale={scale} step={step} ({px} px)"),
                );
                assert_eq!(cached.stats.glyphs, uncached.stats.glyphs);
            }
            assert!(
                hits >= 16,
                "mode={mode:?} scale={scale}: expected TextQuads translation hits under a {ZOOM} zoom, got {hits} over 8 scrolls"
            );
        }
    }
}
