//! What a frame changed since the frame before it, for a window that keeps its last frame
//! (`retained.rs`) and redraws only that, where the rectangles a window arms (`damaged.rs`)
//! don't apply: behind a translucent clear colour or a premultiplied composition, or with a
//! turned or blurred layer in the frame.
//!
//! `prepare` already writes only the instances that differ from what the instance buffer holds.
//! Each one that differs paints, before and after, inside the quad the vertex shader draws for it
//! (`Instance::pixel_bounds`), or, inside an isolated layer, inside the composite of the
//! outermost layer with a target around it, which is all its change can reach. Their union is
//! the frame's damage. Whatever moves pixels without an instance changing (a glyph or image
//! upload or fill, a new viewport, blend mode or fade stops, effect slots and backdrop blurs,
//! native surfaces, GPU springs, a lost staging) damages the whole frame, and so does a change
//! that adds, removes or re-kinds an instance or covers more than half the window.
// Only a window's host reads the damage (`retained`), and the web has none.
#![cfg_attr(target_arch = "wasm32", allow(dead_code))]
use super::*;
use std::sync::Mutex;

/// Changed instances past this many damage the whole frame instead of being tracked.
const MAX_CHANGED: usize = 1024;

/// A damaged area past this share of the window is drawn whole.
const MAX_SHARE: f32 = 0.5;

/// What a prepared frame changed since the prepare before it, in device pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum FrameDamage {
    /// Draw all of it.
    Full,
    /// Nothing that paints changed.
    Nothing,
    /// Only pixels inside these edges `[x0, y0, x1, y1]` (whole pixels, inside the viewport).
    Area([u32; 4]),
}

/// What the last draw did, for tests and diagnostics: the main pass's scissor (`None`: the
/// whole target), the isolated-layer passes it encoded, and the pixels it cleared.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FrameCounts {
    pub(crate) scissor: Option<[u32; 4]>,
    pub(crate) layer_passes: u32,
    pub(crate) cleared: u64,
}

/// A layer's footprint in one frame: its instance span, its planned bounds and, when it drew
/// into a target, the window edges its composite covers.
#[derive(Clone, Copy, Debug)]
pub(super) struct Foot {
    begin: u32,
    end: u32,
    bounds: [f32; 4],
    composite: Option<[f32; 4]>,
}

pub(super) struct Damage {
    /// The frame changed in a way instances don't say.
    full: bool,
    /// Set outside `prepare` (an image upload): the next prepared frame is damaged whole.
    pending_full: bool,
    /// Changed instances, with the union of their painted edges before and after.
    changed: Vec<(u32, Option<[f32; 4]>)>,
    /// The previous frame's layers, by plan index.
    feet: Vec<Foot>,
    pub(super) frame: FrameDamage,
    /// Prepares so far. A retained frame is only damaged relative to the prepare before it.
    pub(super) prepares: u64,
    /// The viewport of the prepare under way, which bounds what an instance paints.
    viewport: (u32, u32),
    /// The glyph atlas's resets and rasterizations as of the last prepare: a glyph drawn into
    /// the atlas, or a slot given to another, changes texels no instance names.
    atlas: Option<(u64, u64)>,
    /// Whether the last prepare drew text with LCD coverage.
    lcd: bool,
    counts: Mutex<FrameCounts>,
}

impl Default for Damage {
    fn default() -> Self {
        Self { full: true, pending_full: true, changed: Vec::new(), feet: Vec::new(), frame: FrameDamage::Full,
            prepares: 0, viewport: (0, 0), atlas: None, lcd: false, counts: Mutex::new(FrameCounts::default()) }
    }
}

impl Damage {
    pub(super) fn begin(&mut self, viewport: (u32, u32)) {
        self.full = std::mem::take(&mut self.pending_full);
        self.changed.clear();
        self.prepares += 1;
        self.viewport = viewport;
    }

    /// The glyph atlas as this prepare found it, before uploading: anything written, filled,
    /// rasterized or reset since the last prepare damages the whole frame.
    pub(super) fn atlas(&mut self, atlas: &Atlas) {
        let now = (atlas.resets(), atlas.rasterized());
        if self.atlas.replace(now) != Some(now) || atlas.has_pending_fills()
            || atlas.dirty.is_some() || atlas.pages.iter().any(|p| p.dirty.is_some()) {
            self.full = true;
        }
    }

    /// Whether this prepare draws text with LCD coverage, which changes every glyph when it flips.
    pub(super) fn lcd(&mut self, lcd: bool) {
        if std::mem::replace(&mut self.lcd, lcd) != lcd { self.full = true; }
    }

    /// Everything this frame shows may have changed.
    pub(super) fn all(&mut self) { self.full = true; }

    /// Whether the frame is damaged whole already, so no further change needs noting.
    pub(super) fn is_all(&self) -> bool { self.full }

    /// The next prepared frame may differ everywhere (textures written outside `prepare`).
    pub(super) fn all_next(&mut self) { self.pending_full = true; }

    /// Instance `at` was `old` and is now `new`.
    pub(super) fn changed(&mut self, at: usize, old: &Instance, new: &Instance) {
        if self.full { return; }
        let kind = new.kind();
        if old.kind() != kind || matches!(kind, Some(Kind::Effect | Kind::BackdropBlur)) || self.changed.len() >= MAX_CHANGED {
            self.full = true;
            return;
        }
        let edges = match (painted(old, self.viewport), painted(new, self.viewport)) {
            (Some(mut a), Some(b)) => { union(&mut a, b); Some(a) }
            (a, b) => a.or(b),
        };
        self.changed.push((at as u32, edges));
    }

    pub(super) fn add(&self, counts: impl FnOnce(&mut FrameCounts)) {
        counts(&mut self.counts.lock().unwrap_or_else(|e| e.into_inner()));
    }

    /// A draw starts: nothing counted yet.
    pub(super) fn count_none(&self) {
        *self.counts.lock().unwrap_or_else(|e| e.into_inner()) = FrameCounts::default();
    }

    /// A whole frame's pass into `view` starts, clearing it or not.
    pub(super) fn count_frame(&self, view: &wgpu::TextureView, clears: bool) {
        let size = view.texture().size();
        let cleared = if clears { u64::from(size.width) * u64::from(size.height) } else { 0 };
        *self.counts.lock().unwrap_or_else(|e| e.into_inner()) = FrameCounts { cleared, ..Default::default() };
    }

    /// Turns what `prepare` noted into the frame's damage, given this frame's layer footprints
    /// (`now`, which become the next frame's previous ones) and the viewport.
    pub(super) fn settle(&mut self, now: Vec<Foot>, viewport: (u32, u32)) {
        let before = std::mem::replace(&mut self.feet, now);
        self.frame = if self.full || before.len() != self.feet.len() {
            FrameDamage::Full
        } else if self.changed.is_empty() {
            FrameDamage::Nothing
        } else {
            let mut edges = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
            for &(at, painted) in &self.changed {
                if let Some(p) = painted { union(&mut edges, p); }
                for feet in [&before, &self.feet] {
                    // Feet are in plan order, outer layers first: the first one around `at` with
                    // a target is the composite its change reaches the window through.
                    if let Some(c) = feet.iter().filter(|f| f.begin <= at && at <= f.end).find_map(|f| f.composite) {
                        union(&mut edges, c);
                    }
                    // A changed scope record moves its clip or flattening: all it holds.
                    for f in feet.iter().filter(|f| f.begin == at || f.end == at) { union(&mut edges, f.bounds); }
                }
            }
            area(edges, viewport)
        };
    }
}

/// Whole pixels covering `edges` inside the viewport, or the whole frame when that's most of it.
fn area(edges: [f32; 4], (vw, vh): (u32, u32)) -> FrameDamage {
    if !edges.iter().all(|e| e.is_finite()) { return if edges[2] < edges[0] { FrameDamage::Nothing } else { FrameDamage::Full } }
    let x0 = edges[0].floor().clamp(0.0, vw as f32) as u32;
    let y0 = edges[1].floor().clamp(0.0, vh as f32) as u32;
    let x1 = edges[2].ceil().clamp(0.0, vw as f32) as u32;
    let y1 = edges[3].ceil().clamp(0.0, vh as f32) as u32;
    if x1 <= x0 || y1 <= y0 { return FrameDamage::Nothing; }
    let share = ((x1 - x0) as f32 * (y1 - y0) as f32) / (vw.max(1) as f32 * vh.max(1) as f32);
    if share > MAX_SHARE { FrameDamage::Full } else { FrameDamage::Area([x0, y0, x1, y1]) }
}

fn union(a: &mut [f32; 4], b: [f32; 4]) {
    a[0] = a[0].min(b[0]); a[1] = a[1].min(b[1]);
    a[2] = a[2].max(b[2]); a[3] = a[3].max(b[3]);
}

/// The window edges an instance's quad can cover, as the vertex shader places it and its clip
/// cuts it (`Instance::damage_quad_bounds`, as `window::surface::damage` reads it), two pixels
/// wider for rasterization. `None` for what paints nothing of its own there: scope records,
/// effect slots, a quad outside its clip or the viewport.
pub(super) fn painted(i: &Instance, (w, h): (u32, u32)) -> Option<[f32; 4]> {
    if matches!(i.kind(), Some(Kind::Layer | Kind::LayerEnd | Kind::Effect | Kind::BackdropBlur)) { return None; }
    let (x0, y0, x1, y1) = i.damage_quad_bounds()?;
    // A quad with no place could be anywhere: `area` draws the frame whole.
    if ![x0, y0, x1, y1].iter().all(|e| e.is_finite()) { return Some([f32::NEG_INFINITY, f32::NEG_INFINITY, f32::INFINITY, f32::INFINITY]); }
    let c = i.clip;
    let (x0, y0) = ((x0.max(c[0]) - 2.0).floor().max(0.0), (y0.max(c[1]) - 2.0).floor().max(0.0));
    let (x1, y1) = ((x1.min(c[2]) + 2.0).ceil().min(w as f32), (y1.min(c[3]) + 2.0).ceil().min(h as f32));
    (x1 > x0 && y1 > y0).then_some([x0, y0, x1, y1])
}

impl Renderer {
    /// This frame's layer footprints (`Damage::settle`).
    pub(super) fn layer_feet(&self) -> Vec<Foot> {
        (0..self.layers_planned()).map(|index| {
            let (begin, end, bounds, composite) = self.layer_reach(index);
            Foot { begin, end, bounds, composite }
        }).collect()
    }

    /// What the last draw encoded: its main scissor, layer passes and cleared pixels.
    #[cfg(test)]
    pub(crate) fn frame_counts(&self) -> FrameCounts { *self.uploads.kept.counts.lock().unwrap() }
}
