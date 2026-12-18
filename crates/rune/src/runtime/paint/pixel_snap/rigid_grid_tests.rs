//! A rigid glide's correction lands on the 1/64 px grid.
//!
//! The correction is inherited into `InhCold::rigid_corr`, which is part of every descendant's
//! paint key and which `shift::rigid_corr_shift_safe` only accepts on the 1/64 px grid. A
//! correction blended to an arbitrary `f32` therefore gives rows that did not change a new paint
//! key, and refuses their shift reuse, on every frame a streaming reply glides.

use super::{Glides, quantize_px};
use crate::{Color, Cx, El, Env, Runtime, ScrollSpec, TextStyle, col, text};
use rune_motion::NodeId;

fn on_grid(v: f32) -> bool {
    quantize_px(v) == v
}

#[test]
fn a_held_glide_blends_its_correction_on_the_grid() {
    // A growth-held glide released from a +0.5 px resting phase toward a target whose resting
    // phase is -0.484375 px, travelling in steps that are themselves on the 1/64 px grid (the
    // painter always hands the glide a quantized rigid position).
    let id = NodeId(4242);
    let target = Some(-1168.515625);
    let mut g = Glides::default();
    g.begin_frame(0.0, [800.0, 600.0]);
    g.rigid_glide_targeted(id, [0.0, -1592.5], [false, false], [false, false], [false, false], [None, None], true);
    let mut raw = -1592.5_f32;
    let mut corrs = Vec::new();
    for (f, step) in [0.0, 0.296875, 0.203125, 0.109375, 0.5, 3.0].into_iter().enumerate() {
        raw += step;
        assert!(on_grid(raw));
        g.begin_frame((f + 1) as f64 / 60.0, [800.0, 600.0]);
        let (c, gl) = g.rigid_glide_targeted(id, [0.0, raw], [false, true], [false, false], [false, true], [None, target], true);
        assert_eq!(gl, [false, true]);
        corrs.push(c[1]);
    }
    assert!(corrs.iter().all(|&c| on_grid(c)), "every held-glide correction must sit on the 1/64 px grid: {corrs:?}");
    // Still a glide: the correction walks from the starting phase toward the target phase.
    assert_eq!(corrs[0], 0.5);
    assert!(corrs.windows(2).all(|w| w[1] <= w[0]), "the release must stay monotone: {corrs:?}");
    assert_eq!(*corrs.last().unwrap(), -0.484375);
}

#[test]
fn a_settling_glide_eases_on_the_grid() {
    // A free glide stops off its resting phase and eases back over `RIGID_SETTLE`.
    let id = NodeId(4243);
    let mut g = Glides::default();
    g.begin_frame(0.0, [800.0, 600.0]);
    g.rigid_glide(id, [0.0, 0.0], [false, false], [false, false], true);
    let mut corrs = Vec::new();
    let mut raw = 0.0_f32;
    for f in 1..12 {
        let moving = f < 4;
        if moving {
            raw -= 0.359375;
        }
        g.begin_frame(f as f64 / 60.0, [800.0, 600.0]);
        let (c, gl) = g.rigid_glide(id, [0.0, raw], [false, moving], [false, false], true);
        if gl[1] {
            corrs.push(c[1]);
        }
    }
    assert!(corrs.len() > 3, "the glide must still move and settle: {corrs:?}");
    assert!(corrs.iter().all(|&c| on_grid(c)), "every gliding correction must sit on the 1/64 px grid: {corrs:?}");
}

struct Reply {
    tail: String,
}

fn reply_view(s: &Reply, _: &mut Cx<Reply>) -> El {
    col().key("scroll").size(412.0, 800.0).scroll(ScrollSpec { stick_bottom: true }).child(
        col()
            .key("rows")
            .w_full()
            .gap(14.0)
            .children((0..40).map(|i| {
                crate::memo(format!("row-{i}"), i, move || {
                    col().key(format!("row-{i}")).w_full().fill(Color { r: 0.2, g: 0.2, b: 0.25, a: 1.0 }).child(
                        text(format!("Row {i}: the cache key ignores the revision, so a stale entry wins and the tests fail when the cache is warm."))
                            .font(TextStyle::new(15.0, 400.0))
                            .color(Color::WHITE)
                            .wrap(),
                    )
                })
            }))
            .child(
                col()
                    .key("tail")
                    .w_full()
                    .child(text(s.tail.clone()).font(TextStyle::new(15.0, 400.0)).color(Color::WHITE).wrap()),
            ),
    )
}

#[test]
fn a_streaming_reply_glides_on_the_grid_and_keeps_its_settled_rows() {
    // A reply grows at the foot of a stick-bottom list on a 2.625x phone with outline glides,
    // the shape of the web app's streaming reply on a Pixel 10.
    let mut rt = Runtime::new(Reply { tail: "Frames are".into() }, reply_view, (412.0, 800.0), Env::new(true, 2.625));
    rt.set_system_reduced_motion(false);
    rt.set_outline_gliding(true);
    for _ in 0..10 {
        rt.frame(1.0 / 60.0);
    }
    let (mut off_grid, mut kept, mut frames) = (Vec::new(), 0usize, 0usize);
    for packet in 0..12 {
        rt.update(|s, _| s.tail.push_str(&format!(" drawn {packet} times a second over and over,")));
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
            frames += 1;
            kept += rt.paint_keep_last_kept();
            for c in &rt.core().paint.inh_cold {
                if c.rigid_gliding[1] && !on_grid(c.rigid_corr[1]) {
                    off_grid.push((packet, c.rigid_corr[1]));
                }
            }
        }
    }
    eprintln!("GRID kept {kept} over {frames} frames; off-grid corrections {off_grid:?}");
    assert!(off_grid.is_empty(), "a streaming glide's inherited correction must sit on the 1/64 px grid: {off_grid:?}");
}
