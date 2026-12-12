//! [`RollingText::every_glyph`](super::RollingText::every_glyph): a label of words that turns
//! over whole. No glyph is matched to the last text, so on a change every old glyph leaves and
//! every new one enters, in a wave from left to right: each new glyph starts its roll a step
//! after the one before it ([`El::enter_delay`]), and each old glyph takes that much longer to
//! leave than the one before it. The wave spans at most [`SPREAD`] more than one glyph's roll,
//! however long the label is. Rebuilding with the same text changes nothing.
//!
//! Each label remembers its last text and glyph ids by its key (per runtime, bounded), apart
//! from the digit wheels' memory.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use rune::text::Run;
use rune::{Color, Edge, El, Spring, SpringPair, TextStyle, Transition, row, text};
use unicode_segmentation::UnicodeSegmentation;

/// The step between neighbours of a short label, in seconds.
const STAGGER: f32 = 0.03;
/// How long after the first glyph the last one starts: short labels keep `STAGGER` per glyph,
/// long ones share this.
const SPREAD: f32 = 0.18;
/// The share of the roll's spring the first glyph leaves on; each glyph after it takes its step
/// longer, so the old text clears from left to right ahead of the new.
const LEAVE: f32 = 0.6;
/// Labels remembered per runtime; the least recently built go first.
pub(crate) const MAX_LABELS: usize = 512;

#[derive(Clone, Default)]
struct Memory {
    clusters: Vec<String>,
    ids: Vec<u64>,
    next: u64,
    used: u64,
}

#[derive(Default)]
struct Store {
    labels: HashMap<String, Memory>,
    tick: u64,
}

fn memory_slot() -> Rc<RefCell<Store>> {
    rune::runtime_slot(Store::default, None)
}

pub(crate) struct Glyph {
    pub cluster: String,
    pub id: u64,
    /// New in this build (it rolls in); otherwise it kept its identity.
    pub entered: bool,
}

/// Each cluster of `text` and its id: a changed text gets fresh ids for all of them, the same
/// text keeps its own. The first build of a label enters nothing.
pub(crate) fn keys(key: &str, text: &str) -> Vec<Glyph> {
    let slot = memory_slot();
    let mut store = slot.borrow_mut();
    store.tick += 1;
    let tick = store.tick;
    let mem = store.labels.entry(key.to_owned()).or_default();
    mem.used = tick;
    // A discarded layout/focus/virtual-row pass must not consume this change's entrance:
    // every build in the commit compares with the same previous label.
    let previous = rune::memo::snapshot(key, mem);
    let mut next = (*previous).clone();
    next.used = tick;
    let new: Vec<&str> = text.graphemes(true).collect();
    let same = previous.clusters.len() == new.len() && previous.clusters.iter().zip(&new).all(|(a, b)| a == b);
    let fresh = previous.clusters.is_empty() && previous.next == 0;
    let glyphs: Vec<Glyph> = if same {
        new.iter().zip(&previous.ids).map(|(c, id)| Glyph { cluster: (*c).to_owned(), id: *id, entered: false }).collect()
    } else {
        new.iter()
            .map(|c| {
                next.next += 1;
                Glyph { cluster: (*c).to_owned(), id: next.next, entered: !fresh }
            })
            .collect()
    };
    next.clusters = glyphs.iter().map(|g| g.cluster.clone()).collect();
    next.ids = glyphs.iter().map(|g| g.id).collect();
    *mem = next;
    if store.labels.len() > MAX_LABELS {
        let mut order: Vec<(u64, String)> =
            store.labels.iter().filter(|(k, _)| k.as_str() != key).map(|(k, m)| (m.used, k.clone())).collect();
        order.sort_unstable();
        for (_, k) in order.into_iter().take(store.labels.len() - MAX_LABELS * 3 / 4) {
            store.labels.remove(&k);
        }
    }
    glyphs
}

/// What [`build`] draws with.
pub(crate) struct Every<'a> {
    pub key: &'a str,
    pub text: &'a str,
    pub font: TextStyle,
    pub color: Color,
    pub spring: Spring,
    pub from: Edge,
    pub trailing: bool,
}

/// The label as a row of keyed glyphs (`{key}.{id}`) that turns over whole, in a wave.
pub(crate) fn build(o: Every<'_>) -> El {
    let glyphs = keys(o.key, o.text);
    // A step that spreads the wave across every entering glyph within SPREAD.
    let entering = glyphs.iter().filter(|g| g.entered).count();
    let step = STAGGER.min(SPREAD / entering.saturating_sub(1).max(1) as f32);
    let edge = (o.font.line_px() * 0.12).max(1.0);
    let push = Transition::push(o.from);
    // The fades sit in padding that negative margins take back out of layout, so the resting
    // glyphs (descenders included) are never faded but rolling glyphs stay soft.
    let side = (o.font.size * 0.3).max(2.0);
    let lead = |e: El| if o.trailing { e.ride_trailing() } else { e.width_leads() };
    let mut e = lead(
        row()
            .key(o.key.to_owned())
            .role("text")
            .label(o.text.to_owned())
            .h(o.font.line_px() + 2.0 * edge)
            .px(side)
            .py(edge)
            .ml(-side)
            .mr(-side)
            .mt(-edge)
            .mb(-edge)
            .motion(o.spring),
    )
    .clip_fade(side, edge, side, edge);
    // The step between neighbours of this text, whatever enters now: the glyphs built here leave
    // by it when the next text comes, each on the spring it was built with.
    let wave = STAGGER.min(SPREAD / glyphs.len().saturating_sub(1).max(1) as f32);
    // Every cell measures as its slice of the whole label shaped once, so the row keeps the
    // run's kerned, fractional advances and the width of the same string set as one text.
    let run = Run::new(o.text);
    let mut rank = 0;
    for (place, (g, (at, _))) in glyphs.into_iter().zip(o.text.grapheme_indices(true)).enumerate() {
        let leave = Spring::new(o.spring.duration * LEAVE + wave * place as f32, 0.0);
        let springs = SpringPair::new(o.spring, leave);
        let (tr, delay) = if g.entered {
            let delay = step * rank as f32;
            rank += 1;
            (push.springs(springs), delay)
        } else {
            (Transition::asymmetric(Transition::identity(), push).springs(springs), 0.0)
        };
        e = e.child(
            lead(
                text(g.cluster)
                    .key(format!("{}.{}", o.key, g.id))
                    .font(o.font)
                    .advance_in(&run, at)
                    .color(o.color)
                    .motion(o.spring)
                    // The row's label reads the whole text; a reader never hears it a glyph at a time.
                    .a11y_hidden(),
            )
            .transition(tr)
            .enter_delay(delay),
        );
    }
    e
}
