//! `scroll_overflow`'s nested growth-deficit walk: skipped while every growth stack rests, taken
//! (and applied) while one moves.
use super::scrolling::overflow_probe::{SKIPPED_MAX, WALKED_MAX, WALKS};
use crate::el::{col, el};
use crate::{Color, Cx, El, Env, GrowthSpec, Runtime, ScrollSpec};

/// Row heights of a growth virtual list (`El::virtual_rows`), as Dozer's chat list builds it.
struct Rows {
    heights: Vec<f32>,
}

/// A 300 pt scroll whose content is a plain column holding the growth virtual list, so
/// `scroll_overflow` reaches the list through the nested walk, not `stack_extent`.
fn view(s: &Rows, _: &mut Cx<Rows>) -> El {
    let list = col()
        .key("rows")
        .w_full()
        .gap(2.0)
        .growth(GrowthSpec::default())
        .virtual_rows(
            s.heights.len(),
            40.0,
            |_: &Rows, i| format!("r{i}").into(),
            |s: &Rows, i| el().w_full().h(s.heights[i]).fill(Color::WHITE),
        );
    col().w_full().h_full().child(
        col()
            .key("scroll")
            .w_full()
            .h(300.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(col().key("wrap").w_full().child(list)),
    )
}

fn settled(heights: Vec<f32>) -> Runtime<Rows> {
    let mut rt = Runtime::new(Rows { heights }, view, (300.0, 400.0), Env::new(true, 2.0));
    rt.frame(0.0);
    for _ in 0..240 {
        rt.frame(1.0 / 120.0);
    }
    rt
}

fn reset() {
    WALKS.with(|w| w.set(0));
    SKIPPED_MAX.with(|m| m.set(0.0));
    WALKED_MAX.with(|m| m.set(0.0));
}

/// Indices of the virtual rows presented now (a row takes its virtual key, `r{i}`).
fn mounted_rows(rt: &Runtime<Rows>) -> std::collections::BTreeSet<usize> {
    rt.elements()
        .iter()
        .filter(|e| !e.exiting)
        .filter_map(|e| e.key.as_deref()?.strip_prefix('r')?.parse().ok())
        .collect()
}

fn scroll_index(rt: &Runtime<Rows>) -> usize {
    rt.tree
        .walk_nodes()
        .find_map(|(i, n)| (n.key.as_deref() == Some("scroll")).then_some(i))
        .expect("the scroll")
}

/// Fork divergence from upstream #7230 (pin): a growth virtual list at rest, scrolled through
/// for 60 frames while it mounts and releases rows, never pays for the nested growth-deficit
/// walk, and the walk it skips would have found nothing.
#[test]
fn a_resting_growth_list_scrolls_without_the_nested_walk() {
    // Rows taller and shorter than the 40 pt estimate, so each mounted row changes the layout.
    let heights = (0..200)
        .map(|i| if i % 3 == 0 { 64.0 } else { 28.0 })
        .collect();
    let mut rt = settled(heights);
    assert!(
        !rt.core().motion.stacks.is_empty(),
        "the list is a growth stack"
    );
    reset();
    let first_rows = mounted_rows(&rt);
    let mut seen = first_rows.clone();
    for _ in 0..60 {
        rt.wheel(150.0, 150.0, -60.0);
        rt.frame(1.0 / 120.0);
        seen.extend(mounted_rows(&rt));
    }
    let walks = WALKS.with(|w| w.get());
    let skipped = SKIPPED_MAX.with(|m| m.get());
    let offset = rt.scroll_offset_f64("scroll").expect("the scroll").1;
    assert!(
        offset > 1000.0,
        "the scroll moved through the list: {offset} pt"
    );
    assert!(
        seen.len() > first_rows.len() + 20,
        "rows mounted mid-scroll: {} at rest, {} by the end",
        first_rows.len(),
        seen.len()
    );
    assert_eq!(
        walks, 0,
        "a resting growth list walked its subtree {walks} times in 60 scrolled frames"
    );
    assert_eq!(
        skipped, 0.0,
        "a skipped walk would have found a {skipped} pt deficit"
    );
    // A mounted row's height changes in place (virtual rows take it without growing): the
    // layout moves this frame while every stack stays at rest, and the skip still hides nothing.
    let mounted = *mounted_rows(&rt).iter().next().expect("a mounted row");
    rt.update(move |s, _| s.heights[mounted] += 90.0);
    for _ in 0..20 {
        rt.wheel(150.0, 150.0, -30.0);
        rt.frame(1.0 / 120.0);
    }
    let skipped = SKIPPED_MAX.with(|m| m.get());
    assert_eq!(
        skipped, 0.0,
        "a skipped walk after a mounted row changed would have found {skipped} pt"
    );
}

/// The same scroll over a plain growth column (no virtual rows), whose appended rows grow in.
fn plain(s: &Rows, _: &mut Cx<Rows>) -> El {
    let stack = col()
        .key("rows")
        .w_full()
        .gap(2.0)
        .growth(GrowthSpec::default())
        .children(
            s.heights
                .iter()
                .enumerate()
                .map(|(i, &h)| el().key(format!("r{i}")).w_full().h(h).fill(Color::WHITE)),
        );
    col().w_full().h_full().child(
        col()
            .key("scroll")
            .w_full()
            .h(300.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(col().key("wrap").w_full().child(stack)),
    )
}

/// A row arrives and grows in while the reader scrolls: the stack moves, so the walk runs,
/// finds the deficit, and `scroll_overflow` follows the presented height, as upstream does.
#[test]
fn a_growing_row_during_a_scroll_still_takes_the_nested_walk() {
    let mut rt = Runtime::new(
        Rows {
            heights: vec![40.0; 20],
        },
        plain,
        (300.0, 400.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);
    for _ in 0..240 {
        rt.frame(1.0 / 120.0);
    }
    let i = scroll_index(&rt);
    let before = rt.core().scroll_overflow(i);
    rt.update(|s, _| s.heights.push(400.0));
    reset();
    let mut overflows = Vec::new();
    for k in 0..240 {
        if k < 40 {
            rt.wheel(150.0, 150.0, -10.0);
        }
        rt.frame(1.0 / 120.0);
        overflows.push(rt.core().scroll_overflow(i));
    }
    let walks = WALKS.with(|w| w.get());
    let walked = WALKED_MAX.with(|m| m.get());
    let skipped = SKIPPED_MAX.with(|m| m.get());
    assert!(walks > 0, "a growing row's stack must be walked");
    assert!(
        walked > 1.0,
        "the walk finds the growing row's deficit, got {walked} pt"
    );
    assert_eq!(
        skipped, 0.0,
        "no walk skipped while it would find a deficit ({skipped} pt)"
    );
    // The overflow follows the presented height as the row grows in, from short of the full
    // 402 pt up to it, rather than taking the layout height at once.
    let (first, last) = (overflows[0], *overflows.last().unwrap());
    assert!(
        first < before + 402.0 - 1.0,
        "the first frame shows the row still growing: {overflows:?}"
    );
    assert!(
        (last - (before + 402.0)).abs() < 0.5,
        "the overflow reaches the grown row: {overflows:?}"
    );
}
