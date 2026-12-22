//! A shared glass card is one draw: its composite lays the plain fill drawn right after it over
//! the glass in the same draw (`Level::tint`, `folded_tint`), and the draw loop skips that fill.
//! Drawn either way, the card looks the same: the scenes here draw each card folded and, with an
//! empty instance between the record and its fill so nothing folds, as two draws, and compare.
use bytemuck::Zeroable;
use std::sync::atomic::Ordering;

use super::BACKDROP_SHARED_FILL;
use rune_render_fx::backdrop_blur::BackdropBlurFxExt as _;
use crate::color::srgb_decode;
use crate::render::cpu_boot::{Pixels, drift};
use crate::render::{
    BackdropFilterDraw, Gpu, Instance, KIND_BACKDROP_BLUR, KIND_GLYPH, Kind, NO_CLIP,
    OFFSCREEN_FORMAT, Offscreen, Renderer,
};
use crate::{BackdropBlur, Color, ColorMatrix, Env, Runtime, el, text};

fn rect_inst(rect: [f32; 4], fill: [f32; 4]) -> Instance {
    Instance {
        rect,
        fill,
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn blur_inst(rect: [f32; 4], sigma: f32) -> Instance {
    Instance {
        rect,
        fill: [BACKDROP_SHARED_FILL, 0.0, 0.0, 1.0],
        clip: NO_CLIP,
        params: [sigma, KIND_BACKDROP_BLUR, 0.0, 1.0],
        ..Zeroable::zeroed()
    }
}

fn folded(renderer: &Renderer) -> u64 {
    renderer
        .backdrop_blur
        .blur_ref()
        .map_or(0, |b| b.folded_fills.load(Ordering::Relaxed))
}

fn draw(
    gpu: &Gpu,
    renderer: &mut Renderer,
    atlas: &mut crate::text::Atlas,
    insts: &[Instance],
    size: (u32, u32),
    clear: [f32; 4],
) -> Vec<u8> {
    let target = Offscreen::new(&gpu.device, size.0, size.1);
    renderer.prepare(&gpu.device, &gpu.queue, atlas, insts, size);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut encoder, &target.view, clear);
    target.copy(&mut encoder);
    gpu.queue.submit([encoder.finish()]);
    target.read(&gpu.device)
}

/// Three shared cards, each with its plain tone drawn right after it, draw three folded cards;
/// a tone with a border, or one over a different rect, keeps its own draw.
#[test]
fn gpu_a_shared_card_and_its_tone_are_one_draw() {
    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    let size = (320u32, 240u32);
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.set_backdrop_reads_target(true);
    let tone = [0.08, 0.08, 0.09, 0.6];
    let mut cards = vec![
        rect_inst([0.0, 0.0, 160.0, 240.0], [1.0, 0.0, 0.0, 1.0]),
        rect_inst([160.0, 0.0, 160.0, 240.0], [0.0, 0.0, 1.0, 1.0]),
    ];
    for k in 0..3 {
        let card = [0.0, 10.0 + k as f32 * 76.0, 320.0, 66.0];
        cards.push(blur_inst(card, 8.0));
        cards.push(rect_inst(card, tone));
    }
    let before = folded(&renderer);
    draw(
        &gpu,
        &mut renderer,
        &mut text.atlas,
        &cards,
        size,
        [0.0, 0.0, 0.0, 1.0],
    );
    assert_eq!(
        folded(&renderer) - before,
        3,
        "each shared card drew its tone in its own draw"
    );

    let mut apart = cards.clone();
    apart[3].border = [1.0, 1.0, 1.0, 1.0];
    apart[3].params[0] = 2.0;
    apart[5].rect[2] -= 1.0;
    apart[7].clip = [0.0, 0.0, 300.0, 240.0];
    let before = folded(&renderer);
    draw(
        &gpu,
        &mut renderer,
        &mut text.atlas,
        &apart,
        size,
        [0.0, 0.0, 0.0, 1.0],
    );
    assert_eq!(
        folded(&renderer) - before,
        0,
        "a bordered, resized or differently clipped tone draws apart"
    );
}

fn srgb(r: u8, g: u8, b: u8) -> Color {
    Color {
        r: srgb_decode(r as f32 / 255.0),
        g: srgb_decode(g as f32 / 255.0),
        b: srgb_decode(b as f32 / 255.0),
        a: 1.0,
    }
}

/// A glass treatment: luma held under a ceiling (dark) or over a floor (light), saturated.
fn treatment(dark: bool) -> ColorMatrix {
    let (scale, lift) = if dark { (0.30, 0.0) } else { (0.20, 0.80) };
    let luma = [0.2126, 0.7152, 0.0722];
    let row = |channel: usize| {
        let mut row = [0.0; 5];
        for (k, weight) in luma.iter().enumerate() {
            row[k] = scale * ((1.0 - 1.35) * weight + if k == channel { 1.35 } else { 0.0 });
        }
        row[4] = lift;
        row
    };
    ColorMatrix::from_rows([row(0), row(1), row(2), [0.0, 0.0, 0.0, 1.0, 0.0]])
}

/// A picture, and over it a rounded card with words on it and a square edge-to-edge card, each
/// a shared glass card of its theme's tone.
fn glass_page(dark: bool, w: f32, h: f32) -> Runtime<(bool, f32, f32)> {
    Runtime::new(
        (dark, w, h),
        |&(dark, w, h), _| {
            let (tone, ink) = if dark {
                (srgb(32, 33, 38).alpha(0.62), Color::WHITE)
            } else {
                (srgb(246, 246, 248).alpha(0.7), srgb(20, 20, 24))
            };
            let glass = BackdropBlur::new(12.0)
                .shared()
                .color_matrix(treatment(dark));
            let mut page = el().size(w, h).fill(srgb(40, 60, 90));
            for k in 0..6 {
                let hue = [srgb(200, 90, 70), srgb(60, 175, 110), srgb(240, 210, 90)][k % 3];
                page = page.child(el().absolute(k as f32 * 40.0, 0.0).size(40.0, h).fill(hue));
            }
            page.child(
                el().absolute(14.0, 18.0)
                    .size(w - 28.0, 74.0)
                    .radius(14.0)
                    .fill(tone)
                    .backdrop_blur(glass)
                    .child(text("Words over the glass").color(ink))
                    .child(
                        el().absolute(12.0, 44.0)
                            .size(120.0, 8.0)
                            .radius(4.0)
                            .fill(ink),
                    ),
            )
            .child(
                el().absolute(0.0, 108.0)
                    .size(w, 60.0)
                    .fill(tone)
                    .backdrop_blur(glass),
            )
        },
        (w, h),
        Env::new(dark, 1.0),
    )
}

/// The instances with an empty rect after each shared record, so no record folds its fill; the
/// filter draws follow their records.
fn unfolded(
    insts: &[Instance],
    filters: &[BackdropFilterDraw],
) -> (Vec<Instance>, Vec<BackdropFilterDraw>, usize) {
    let mut out = Vec::with_capacity(insts.len() + 4);
    let mut moved = Vec::new();
    for i in insts {
        moved.push(out.len() as u32);
        out.push(*i);
        if i.kind() == Some(Kind::BackdropBlur) && i.fill[0] == BACKDROP_SHARED_FILL {
            out.push(rect_inst([0.0; 4], [0.0; 4]));
        }
    }
    let filters = filters
        .iter()
        .map(|f| BackdropFilterDraw {
            instance: moved[f.instance as usize],
            ..*f
        })
        .collect();
    let spacers = out.len() - insts.len();
    (out, filters, spacers)
}

/// A shared glass card drawn as one draw looks as it does drawn as glass then tone: light and
/// dark, its rounded corners, its square edge-to-edge sibling and the words on it.
#[test]
fn gpu_a_folded_card_looks_as_glass_then_tone() {
    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    let (w, h) = (240u32, 180u32);
    for dark in [false, true] {
        let mut rt = glass_page(dark, w as f32, h as f32);
        rt.frame(0.0);
        let core = rt.core_mut();
        let insts = core.instances.clone();
        let filters = core.backdrop_filters().to_vec();
        assert_eq!(filters.len(), 2, "both cards take the glass treatment");
        assert!(
            insts
                .iter()
                .any(|i| i.kind() == Some(Kind::Rect) && i.radii[0] != 0.0),
            "a rounded card"
        );
        assert!(
            insts.iter().any(|i| i.params[1] == KIND_GLYPH),
            "words on the card"
        );
        let clear = core.clear_color();
        let fade_stops = core.fade_stops();
        // Drawn as a window draws a runtime's frame (`backdrop_blur_filter_tests`' `render_gpu_rt`),
        // both ways by one renderer, which holds the glyph pages the atlas uploads once.
        let format = rune_gpu::TextureFormat::Bgra8Unorm;
        let mut renderer = Renderer::new(&gpu.device, format);
        // Light draws with sRGB blending, dark without: both blend spaces a window may use.
        renderer.set_srgb_blend(!dark);
        renderer.set_fade_stops(fade_stops);
        let mut render =
            |insts: &[Instance], filters: &[BackdropFilterDraw], atlas: &mut crate::text::Atlas| {
                let before = folded(&renderer);
                renderer.set_backdrop_filters(filters);
                renderer.prepare_ui(&gpu.device, &gpu.queue, atlas, insts, (w, h));
                let target = Offscreen::with_format(&gpu.device, w, h, format);
                let mut encoder = gpu.device.create_command_encoder(&Default::default());
                renderer.draw(&mut encoder, &target.view, clear);
                target.copy(&mut encoder);
                renderer.submit(&gpu.queue, encoder);
                (target.read(&gpu.device), folded(&renderer) - before)
            };
        let (one, folds) = render(&insts, &filters, &mut core.text.atlas);
        let (spread, spread_filters, spacers) = unfolded(&insts, &filters);
        assert_eq!(spacers, 2, "two shared cards");
        let (apart, apart_folds) = render(&spread, &spread_filters, &mut core.text.atlas);
        assert_eq!(folds, 2, "dark={dark}: both cards drew in one draw");
        assert_eq!(apart_folds, 0, "dark={dark}: drawn apart, nothing folded");
        let at = |px: &[u8], x: u32, y: u32| {
            let i = ((y * w + x) * 4) as usize;
            [px[i + 2], px[i + 1], px[i]]
        };
        // The scene drew: stripes on the page, and a card that is neither page nor stripe.
        assert_ne!(
            at(&apart, 20, 100),
            at(&apart, 60, 100),
            "dark={dark}: the picture drew"
        );
        let page = [
            at(&apart, 20, 100),
            at(&apart, 60, 100),
            at(&apart, 100, 100),
        ];
        assert!(
            !page.contains(&at(&apart, 120, 60)),
            "dark={dark}: the card drew over the picture"
        );
        let d = drift(
            Pixels::bgra(&one, w, h, w as usize * 4),
            Pixels::bgra(&apart, w, h, w as usize * 4),
        );
        // The words drew in both: ink well away from the card's glass on the line they sit on.
        let inked = |px: &[u8]| {
            let glass = at(px, 200, 26);
            (14..140)
                .flat_map(|x| (19..33).map(move |y| (x, y)))
                .filter(|&(x, y)| (0..3).any(|c| at(px, x, y)[c].abs_diff(glass[c]) > 60))
                .count()
        };
        assert!(
            inked(&one) > 40 && inked(&apart) > 40,
            "dark={dark}: words on the card, {} and {}",
            inked(&one),
            inked(&apart)
        );
        assert_eq!(
            d.over_two, 0,
            "dark={dark}: one draw drifted from glass then tone: {d:?}"
        );
    }
}
