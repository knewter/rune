//! A finger that lands on a sideways viewport inside a vertical one (a wide code block in a
//! chat): its travel to the slop picks the viewport it pans. Mostly along, or a diagonal not
//! twice as far across, it pans the vertical one; twice as far across, the sideways one, if that
//! can still move the way the finger drags it; one at its end that way passes the finger on (to
//! a swipe around it), and only with nowhere else to go rubber-bands. The pan keeps its viewport
//! until the finger lifts, and the fling goes to that one. Under the phone's conventions and
//! without them alike.
use super::*;
use crate::{ScrollSpec, col, el, text};

#[derive(Default)]
struct S {
    /// Swipes begun on the page (`Phase::Down`).
    swipes: usize,
    /// Whether the page hears a swipe.
    swiping: bool,
}

const WIDE: &str = "cargo test -p rune --features markdown and-arguments-that-run-far-off-the-right-edge-of-a-phone";

/// A 400 x 600 page holding a chat (a vertical viewport), whose middle message has a wide
/// block (a sideways viewport) between lines of prose.
fn view(s: &S, _: &mut Cx<S>) -> El {
    let message = |i: usize| {
        let row = col().key(format!("m{i}")).w_full().gap(8.0).pb(12.0)
            .child(text(format!("message {i}: prose that wraps across the column")).wrap().selectable(true));
        if i != 6 { return row.child(el().w_full().h(120.0)); }
        row.child(col().key("wide").w_full().scroll_x()
            .child(col().px(10.0).py(8.0).children((0..6).map(|l| text(format!("{l} {WIDE}")).selectable(true)))))
    };
    let page = col().key("page").size(400.0, 600.0)
        .child(col().key("chat").w_full().h(600.0).scroll(ScrollSpec { stick_bottom: false }).children((0..12).map(message)));
    if s.swiping {
        page.on_swipe(|s: &mut S, d: &mut Drag, _| if d.phase == Phase::Down { s.swipes += 1 })
    } else {
        page
    }
}

/// The chat scrolled so the wide block stands mid-window, the block at `at` (0 its start, 1 its
/// end) of its sideways range. Returns the rig and a point in the middle of the block.
fn rig(phone: bool, swiping: bool, at: f64) -> (Runtime<S>, (f32, f32)) {
    let mut rt = Runtime::new(S { swipes: 0, swiping }, view, (400.0, 600.0), Env::default());
    rt.set_phone_touch(phone);
    rt.frame(0.0);
    let (chat, wide) = (id(&rt, "chat"), id(&rt, "wide"));
    let r = rect(&rt, "wide");
    let st = rt.scroll.scrolls.get_mut(&chat).unwrap();
    st.offset = f64::from(r[1] + r[3] / 2.0 - 300.0).clamp(0.0, st.max);
    let max = rt.scroll.scrolls[&wide].x.max;
    assert!(max > 200.0, "the block is wider than the window: {max}");
    rt.scroll.scrolls.get_mut(&wide).unwrap().x.offset = max * at;
    rt.frame(0.1);
    let r = rect(&rt, "wide");
    (rt, (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0))
}

fn id(rt: &Runtime<S>, key: &str) -> NodeId {
    rt.tree.walk_nodes().find(|(_, n)| n.key.as_deref() == Some(key)).expect(key).1.id
}

fn rect(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).expect(key).rect
}

/// (the chat's offset, the block's sideways offset).
fn offsets(rt: &Runtime<S>) -> (f64, f64) {
    (rt.scroll.scrolls[&id(rt, "chat")].offset, rt.scroll.scrolls[&id(rt, "wide")].x.offset)
}

/// A finger from `at` travelling `len` points at `deg` degrees clockwise from straight down
/// (90 is leftward on screen: `dx = -len sin deg`), in 12 moves 10 ms apart, lifted after
/// resting so nothing coasts.
fn swipe(rt: &mut Runtime<S>, (x, y): (f32, f32), deg: f32, len: f32) {
    let (dx, dy) = (-len * deg.to_radians().sin(), len * deg.to_radians().cos());
    rt.touch(1, TouchPhase::Started, x, y, 1.0);
    for i in 1..=12 {
        let k = i as f32 / 12.0;
        rt.touch(1, TouchPhase::Moved, x + dx * k, y + dy * k, 1.0 + i as f64 * 0.01);
    }
    rt.touch(1, TouchPhase::Ended, x + dx, y + dy, 1.5);
    for f in 1..=90 { rt.frame(1.5 + f as f64 / 60.0); }
}

#[test]
fn a_mostly_vertical_finger_on_a_wide_block_scrolls_the_chat_wherever_the_block_stands() {
    for phone in [false, true] {
        for at in [0.0, 0.5, 1.0] {
            // Straight down and up, 20 degrees off either way, and the four diagonals.
            for deg in [0.0, 180.0, 20.0, -20.0, 160.0, 200.0, 45.0, -45.0, 135.0, 225.0] {
                let (mut rt, p) = rig(phone, true, at);
                let (chat, wide) = offsets(&rt);
                swipe(&mut rt, p, deg, 120.0);
                let (chat_after, wide_after) = offsets(&rt);
                let down = deg.to_radians().cos() > 0.0;
                let moved = if down { chat - chat_after } else { chat_after - chat };
                let case = format!("phone {phone}, block at {at}, {deg} degrees");
                assert!(moved > 50.0, "{case}: the chat follows the finger: {chat} -> {chat_after}");
                assert_eq!(wide_after, wide, "{case}: the block stays where it was");
                assert_eq!(rt.state.swipes, 0, "{case}: no swipe");
            }
        }
    }
}

#[test]
fn a_mostly_sideways_finger_scrolls_the_block_while_it_can_and_then_passes_to_the_swipe() {
    for phone in [false, true] {
        for at in [0.0, 0.5, 1.0] {
            // 10 degrees off leftward (90) and rightward (270), either side.
            for deg in [80.0, 100.0, 260.0, 280.0] {
                let (mut rt, p) = rig(phone, true, at);
                let (chat, wide) = offsets(&rt);
                swipe(&mut rt, p, deg, 120.0);
                let (chat_after, wide_after) = offsets(&rt);
                let rightward = deg > 180.0;
                // A finger moving right drags the content right, toward the block's start.
                let can = if rightward { at > 0.0 } else { at < 1.0 };
                let case = format!("phone {phone}, block at {at}, {deg} degrees");
                assert_eq!(chat_after, chat, "{case}: the chat stays put");
                if can {
                    let moved = if rightward { wide - wide_after } else { wide_after - wide };
                    assert!(moved > 50.0, "{case}: the block follows the finger: {wide} -> {wide_after}");
                    assert_eq!(rt.state.swipes, 0, "{case}: the block's, not the page's swipe");
                } else {
                    assert_eq!(wide_after, wide, "{case}: the block at its end stays there");
                    assert_eq!(rt.state.swipes, 1, "{case}: the page swipes instead");
                }
            }
        }
    }
}

#[test]
fn a_block_at_its_end_with_nothing_around_it_to_take_the_finger_rubber_bands() {
    for phone in [false, true] {
        let (mut rt, p) = rig(phone, false, 0.0);
        let chat = offsets(&rt).0;
        rt.touch(1, TouchPhase::Started, p.0, p.1, 1.0);
        rt.touch(1, TouchPhase::Moved, p.0 + 40.0, p.1 + 4.0, 1.01);
        rt.touch(1, TouchPhase::Moved, p.0 + 80.0, p.1 + 8.0, 1.02);
        let (chat_held, wide_held) = offsets(&rt);
        assert!(wide_held < -10.0, "phone {phone}: the block stretches past its start: {wide_held}");
        assert_eq!(chat_held, chat, "phone {phone}: the chat stays put");
        rt.touch(1, TouchPhase::Ended, p.0 + 80.0, p.1 + 8.0, 1.5);
        for f in 1..=90 { rt.frame(1.5 + f as f64 / 60.0); }
        assert_eq!(offsets(&rt), (chat, 0.0), "phone {phone}: and springs back");
    }
}

#[test]
fn the_travel_to_the_slop_picks_the_viewport_not_the_first_move_and_the_pan_keeps_it() {
    for phone in [false, true] {
        let (mut rt, (x, y)) = rig(phone, true, 0.5);
        let (chat, wide) = offsets(&rt);
        rt.touch(1, TouchPhase::Started, x, y, 1.0);
        // A first move almost wholly sideways, inside the slop, then the finger goes down.
        rt.touch(1, TouchPhase::Moved, x - 6.0, y + 1.0, 1.01);
        rt.touch(1, TouchPhase::Moved, x - 7.0, y + 30.0, 1.02);
        // Past the slop the pan is the chat's, however far sideways the finger wanders after.
        rt.touch(1, TouchPhase::Moved, x - 120.0, y + 40.0, 1.03);
        rt.touch(1, TouchPhase::Moved, x - 200.0, y + 60.0, 1.04);
        let (chat_now, wide_now) = offsets(&rt);
        assert!((chat - chat_now - 60.0).abs() < 1.0, "phone {phone}: the chat follows the finger down: {chat} -> {chat_now}");
        assert_eq!(wide_now, wide, "phone {phone}: and the block never moves");
        rt.touch(1, TouchPhase::Ended, x - 200.0, y + 60.0, 1.045);
        for f in 1..=30 { rt.frame(1.05 + f as f64 / 60.0); }
        let (chat_coast, wide_coast) = offsets(&rt);
        assert!(chat_coast < chat_now - 20.0, "phone {phone}: the fling carries the chat on: {chat_now} -> {chat_coast}");
        assert_eq!(wide_coast, wide, "phone {phone}: and not the block");
        assert_eq!(rt.state.swipes, 0);
    }
}

#[test]
fn a_flung_block_coasts_and_the_chat_stays() {
    for phone in [false, true] {
        let (mut rt, p) = rig(phone, true, 0.5);
        let (chat, wide) = offsets(&rt);
        rt.touch(1, TouchPhase::Started, p.0, p.1, 1.0);
        for i in 1..=6 { rt.touch(1, TouchPhase::Moved, p.0 - 10.0 * i as f32, p.1 + i as f32, 1.0 + i as f64 * 0.01); }
        rt.touch(1, TouchPhase::Ended, p.0 - 60.0, p.1 + 6.0, 1.065);
        let lifted = offsets(&rt).1;
        assert!((lifted - wide - 60.0).abs() < 1.0, "phone {phone}: the block followed the finger: {wide} -> {lifted}");
        for f in 1..=30 { rt.frame(1.07 + f as f64 / 60.0); }
        let (chat_after, wide_after) = offsets(&rt);
        assert!(wide_after > lifted + 20.0, "phone {phone}: and coasts on: {lifted} -> {wide_after}");
        assert_eq!(chat_after, chat, "phone {phone}: the chat stays put");
    }
}

/// A vertical list with room inside the vertical chat keeps a finger that lands on it, even at
/// its top, as before: same-axis viewports don't hand a touch on.
#[test]
fn a_vertical_list_inside_the_chat_still_keeps_the_finger() {
    fn nested(_: &(), _: &mut Cx<()>) -> El {
        col().key("chat").size(300.0, 400.0).scroll(ScrollSpec { stick_bottom: false })
            .child(el().w_full().h(300.0))
            .child(col().key("inner").w_full().h(150.0).scroll(ScrollSpec { stick_bottom: false })
                .children((0..10).map(|i| el().key(format!("r{i}")).w_full().h(40.0))))
            .child(el().w_full().h(300.0))
    }
    let mut rt = Runtime::new((), nested, (300.0, 400.0), Env::default());
    rt.frame(0.0);
    let find = |rt: &Runtime<()>, key: &str| rt.tree.walk_nodes().find(|(_, n)| n.key.as_deref() == Some(key)).unwrap().1.id;
    let (chat, inner) = (find(&rt, "chat"), find(&rt, "inner"));
    rt.scroll.scrolls.get_mut(&chat).unwrap().offset = 100.0;
    rt.frame(0.1);
    rt.touch(1, TouchPhase::Started, 150.0, 270.0, 1.0);
    rt.touch(1, TouchPhase::Moved, 150.0, 300.0, 1.01);
    rt.touch(1, TouchPhase::Moved, 150.0, 330.0, 1.02);
    assert_eq!(rt.scroll.scrolls[&chat].offset, 100.0, "the chat stays put");
    assert!(rt.scroll.scrolls[&inner].offset < -5.0, "the list at its top stretches: {}", rt.scroll.scrolls[&inner].offset);
    rt.touch(1, TouchPhase::Ended, 150.0, 330.0, 1.5);
}
