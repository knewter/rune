//! Shared backdrop blurs (`BackdropBlur::shared`) in the batch planner: every shared record of
//! the frame pass is one batch over one tile, whatever is drawn between them.
use bytemuck::Zeroable;

use super::super::{PreparedInput, pack_area_limit, plan_region, shared_plan, union_plan};
use super::plan_batches;
use crate::backdrop_blur::{BACKDROP_SHARED_FILL, is_shared};
use crate::{Instance, KIND_BACKDROP_BLUR, NO_CLIP};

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

fn inputs(instances: &[Instance], vp: (u32, u32)) -> Vec<PreparedInput> {
    let mut out: Vec<PreparedInput> = instances
        .iter()
        .enumerate()
        .filter(|(_, i)| i.params[1] == KIND_BACKDROP_BLUR)
        .map(|(at, i)| PreparedInput {
            at: at as u32,
            target: None,
            batchable: true,
            shared: is_shared(i),
            plan: plan_region(i, vp).unwrap(),
        })
        .collect();
    if let Some(union) = union_plan(out.iter().filter(|i| i.shared).map(|i| i.plan)) {
        for i in out.iter_mut().filter(|i| i.shared) { i.plan = union; }
    }
    out
}

#[test]
fn shared_blurs_are_one_batch_over_one_tile_whatever_is_drawn_between_them() {
    let vp = (320, 240);
    let (max_dim, max_area) = pack_area_limit(vp.0, vp.1, 4096);
    let plain = column(false);
    let groups = plan_batches(&inputs(&plain, vp), &plain, &[], true, max_dim, max_area, |_| None);
    assert_eq!(groups.len(), 3, "words under the next card's reach split ordinary blurs");

    let cards = column(true);
    let ins = inputs(&cards, vp);
    let groups = plan_batches(&ins, &cards, &[], true, max_dim, max_area, |_| None);
    assert_eq!(groups.len(), 1, "shared blurs are one batch");
    assert_eq!(groups[0].members, vec![0, 1, 2]);
    assert!(groups[0].tiles.windows(2).all(|t| t[0] == t[1]), "over one tile");
    let union = ins[0].plan.region;
    for i in &ins {
        let own = plan_region(&cards[i.at as usize], vp).unwrap().region;
        assert!(own[0] >= union[0] && own[1] >= union[1] && own[2] <= union[2] && own[3] <= union[3]);
    }
}

#[test]
fn a_shared_blur_beside_an_ordinary_one_keeps_both() {
    let vp = (320, 240);
    let (max_dim, max_area) = pack_area_limit(vp.0, vp.1, 4096);
    let mut scene = column(true);
    // A bar over everything, drawn last: an ordinary blur sees the cards under it.
    scene.push(blur_inst([0.0, 200.0, 320.0, 40.0], 8.0, false));
    let ins = inputs(&scene, vp);
    let groups = plan_batches(&ins, &scene, &[], true, max_dim, max_area, |_| None);
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0].members, vec![0, 1, 2]);
    assert_eq!(groups[1].members, vec![3]);
    assert!(!ins[3].shared);
}

/// Glass cards scrolling inside a transcript: the shared tile is the room their clip gives
/// them, not where they are this frame, so a frame that only scrolls them keeps the tile it
/// blurred (15 Dec, the Pixel 10: 22 re-blurs in one second of a transcript scroll, each
/// because the cards' union had moved past the kept tile).
#[test]
fn scrolling_shared_blurs_inside_their_clip_keeps_one_tile() {
    let vp = (320, 640);
    let clip = [0.0, 80.0, 320.0, 560.0];
    let tile = |scroll: f32| {
        let cards = (0..4).map(|k| Instance { clip, ..blur_inst([16.0, 60.0 + k as f32 * 150.0 - scroll, 288.0, 120.0], 8.0, true) });
        let plan = union_plan(cards.map(|c| shared_plan(&c, vp).unwrap())).unwrap();
        (plan.levels, plan.region.map(f32::to_bits), plan.origin.map(f32::to_bits), plan.size)
    };
    for scroll in [3.0, 37.0, 75.0, 140.0] {
        assert_eq!(tile(scroll), tile(0.0), "scrolled {scroll} px");
    }
    // A shared blur with no clip is planned on its own rectangle, as before.
    let free = blur_inst([16.0, 60.0, 288.0, 120.0], 8.0, true);
    assert_eq!(shared_plan(&free, vp).unwrap().region.map(f32::to_bits), plan_region(&free, vp).unwrap().region.map(f32::to_bits));
}
