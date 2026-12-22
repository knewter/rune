//! `El::min_hit` and `rune::set_min_hit`: the box a press lands in grown about a control drawn
//! smaller than a finger, while what is drawn and laid out stays its own size.
use super::*;

use rune_el::runtime::{min_hit_used, note_min_hit_used};

rune_core::tls::thread_local! {
    static MIN_HIT: std::cell::Cell<f32> = const { std::cell::Cell::new(0.0) };
}

/// The least side, in points, of the box a press lands in for every element on this thread that
/// takes a press or is a text field and sets no [`El::min_hit`](crate::El::min_hit) of its own:
/// 48 where the window is touched (Material's minimum target), 0 (the default) with a pointer.
/// Nothing is drawn or laid out differently; see [`El::min_hit`](crate::El::min_hit) for how a
/// grown box yields to what is under the finger.
pub fn set_min_hit(side: f32) {
    let side = side.max(0.0);
    if side > 0.0 { note_min_hit_used(); }
    MIN_HIT.with(|cell| cell.set(side));
}

/// Edges (x0 y0 x1 y1) grown evenly about their centre until each side is at least `side`
/// (`El::min_hit`); unchanged where they already are, or `side` is 0.
#[doc(hidden)] pub fn grown(r: [f32; 4], side: f32) -> [f32; 4] {
    let (dx, dy) = (((side - (r[2] - r[0])) / 2.0).max(0.0), ((side - (r[3] - r[1])) / 2.0).max(0.0));
    [r[0] - dx, r[1] - dy, r[2] + dx, r[3] + dy]
}

impl RuntimeCore {
    /// The least side of the box node `i` is reached in: its own `El::min_hit`, else the thread's
    /// ([`set_min_hit`]) where it takes a press or is a text field.
    #[doc(hidden)] pub fn min_hit_of(&self, i: usize) -> f32 {
        let n = self.tree.node(i);
        let own = n.cold.get().map_or(0.0, |c| c.min_hit);
        if own > 0.0 { return own; }
        let side = MIN_HIT.with(std::cell::Cell::get);
        if side > 0.0 && (n.handlers.get().is_some_and(|h| h.on_press.is_some()) || n.input.is_some() || n.role() == "textbox") { side } else { 0.0 }
    }

    /// This frame's grown boxes (`El::min_hit`), in paint order: for each element with a hit
    /// drawn under its least reach, its drawn box grown about its centre inside the clips around
    /// it. Empty, and looking at nothing, until something on the thread asks for a grown box.
    #[doc(hidden)] pub fn grown_hits(&self) -> &[(NodeId, [f32; 4])] {
        if !min_hit_used() { return &[]; }
        self.hit.grown.get_or_init(|| {
            let s = self.env.scale;
            let mut out: Vec<(NodeId, [f32; 4])> = Vec::new();
            for &(id, _) in self.hit.hits() {
                // A text with links has a hit for each: one grown box for the element.
                if out.last().is_some_and(|&(last, _)| last == id) { continue; }
                let Some(&i) = self.tree.node_index.get(&id) else { continue };
                let side = self.min_hit_of(i);
                if side <= 0.0 { continue; }
                // Its box and the clip around it, in the points its hits are in: a turned layer's
                // own (`hit_contains` unturns the point), a spatial scope's own (it takes the
                // scope's offset off the point), the window's otherwise.
                let parent = self.tree.node(i).parent();
                let turned = self.turn_of(i).and_then(|_| self.paint.unturned_drawn.get(i));
                let (r, clip, off) = match turned {
                    Some(&(b, _)) => {
                        let turn = self.paint.inh_scratch.get(i).map(|h| self.paint.inh_mod_of(h).turn);
                        let clip = parent
                            .filter(|&p| self.paint.inh_scratch.get(p).map(|h| self.paint.inh_mod_of(h).turn) == turn)
                            .and_then(|p| self.paint.unturned_drawn.get(p))
                            .map_or(NO_CLIP, |u| u.1);
                        (b, clip, [0.0; 2])
                    }
                    None => (
                        self.drawn_edges(i),
                        crate::runtime::elements::spatial_clip_px_from(
                            &self.paint,
                            i,
                            parent.and_then(|p| self.paint.inh_scratch.get(p)).map_or(NO_CLIP, |h| self.paint.inh_clip_of(h)),
                        ),
                        self.spatial_offset_point(i, 0.0, 0.0),
                    ),
                };
                if r[2] - r[0] >= side && r[3] - r[1] >= side { continue; }
                let (g, c) = (grown(r, side), clip.map(|v| v / s));
                let g = if parent.is_some() { intersect(g, c) } else { g };
                if g[2] > g[0] && g[3] > g[1] { out.push((id, [g[0] - off[0], g[1] - off[1], g[2] - off[0], g[3] - off[1]])); }
            }
            out
        })
    }

    /// Whether (x, y) is in the box node `id` is reached in: where it is drawn, or its grown box.
    #[doc(hidden)] pub fn reached(&self, id: NodeId, x: f32, y: f32) -> bool {
        self.hit.hits().iter().chain(self.grown_hits()).any(|&(hit, r)| hit == id && self.hit_contains(hit, r, x, y))
    }

    /// Where a control's grown box (`El::min_hit`) holds (x, y), that control, unless the point is
    /// on `direct`, something else that takes input and does not contain the control: what is
    /// under the finger wins, as Compose's minimum touch target yields.
    #[doc(hidden)] pub fn grown_target(&self, x: f32, y: f32, direct: Option<usize>) -> Option<usize> {
        let grown = self.grown_hits();
        if grown.is_empty() { return direct; }
        let near = grown.iter().rev().find_map(|&(id, r)| {
            if !self.hit_contains(id, r, x, y) { return None; }
            let i = *self.tree.node_index.get(&id)?;
            (self.is_primary_target_at(i, x, y) && direct.is_none_or(|d| d != i && self.node_holds(d, i))).then_some(i)
        });
        near.or(direct)
    }
}
