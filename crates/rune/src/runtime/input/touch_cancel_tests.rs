//! `Runtime::cancel_touch`: the surface went away under the fingers. And the two-finger pinch as
//! an app with `El::on_magnify` under the fingers hears it.
use super::*;
use crate::{GesturePhase, MagnifyEvent, ScrollSpec, col, el};

#[derive(Default)]
struct S {
    taps: Vec<usize>,
    /// Each drag phase heard: (phase, cancelled).
    drags: Vec<(Phase, bool)>,
}

fn view(_: &S, _: &mut Cx<S>) -> El {
    col().size(200.0, 300.0)
        .child(el().key("knob").size(200.0, 40.0).on_drag(|s: &mut S, d: &mut Drag, _| s.drags.push((d.phase, d.cancelled()))))
        .child(col().key("list").w_full().h(200.0).scroll(ScrollSpec { stick_bottom: false })
            .children((0..30).map(|i| el().key(format!("row{i}")).w_full().h(40.0).on_press(move |s: &mut S| s.taps.push(i)))))
}

fn rig() -> Runtime<S> {
    let mut rt = Runtime::new(S::default(), view, (200.0, 300.0), Env::default());
    rt.frame(0.0);
    rt
}

fn offset(rt: &Runtime<S>) -> f64 {
    let id = rt.tree.walk_nodes().find(|(_, n)| n.key.as_deref() == Some("list")).unwrap().1.id;
    rt.scroll.scrolls[&id].offset
}

#[test]
fn cancel_touch_ends_a_resting_finger_without_a_click() {
    let mut rt = rig();
    rt.touch(1, TouchPhase::Started, 100.0, 70.0, 0.0);
    assert!(rt.touching());
    rt.cancel_touch();
    rt.frame(1.0 / 60.0);
    assert!(!rt.touching(), "no finger is left down");
    assert!(rt.state.taps.is_empty(), "nothing it pressed is clicked");
    assert_eq!(rt.wake_deadline(), None, "and no long press is left armed");
    // The lift the host never sends is not waited for: the next finger taps as usual.
    rt.touch(2, TouchPhase::Started, 100.0, 70.0, 1.0);
    rt.touch(2, TouchPhase::Ended, 100.0, 70.0, 1.05);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.taps, [0]);
    // With no finger down it does nothing.
    rt.cancel_touch();
    assert!(!rt.touching());
}

#[test]
fn cancel_touch_ends_a_pan_without_a_fling_and_a_drag_as_cancelled() {
    let mut rt = rig();
    rt.touch(1, TouchPhase::Started, 100.0, 200.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 100.0, 150.0, 0.01);
    rt.frame(1.0 / 60.0);
    let panned = offset(&rt);
    assert!(panned >= 40.0, "the list followed the finger: {panned}");
    rt.cancel_touch();
    for _ in 0..30 { rt.frame(1.0 / 60.0); }
    assert_eq!(offset(&rt), panned, "a cancelled pan throws nothing");
    assert!(rt.state.taps.is_empty());

    rt.touch(2, TouchPhase::Started, 20.0, 20.0, 1.0);
    rt.touch(2, TouchPhase::Moved, 60.0, 30.0, 1.01);
    rt.cancel_touch();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drags.last(), Some(&(Phase::Up, true)), "the drag hears a cancelled Up: {:?}", rt.state.drags);
    assert!(!rt.touching());
}

#[derive(Default)]
struct Zoom {
    taps: usize,
    scale: f32,
    phases: Vec<GesturePhase>,
}

fn zoomable(_: &Zoom, _: &mut Cx<Zoom>) -> El {
    el().key("canvas").size(300.0, 300.0)
        .on_press(|s: &mut Zoom| s.taps += 1)
        .on_magnify(|s: &mut Zoom, e: MagnifyEvent, _| { s.scale *= 1.0 + e.delta; s.phases.push(e.phase); true })
}

#[test]
fn two_fingers_pinch_the_magnify_handlers_and_press_nothing() {
    let mut rt = Runtime::new(Zoom { scale: 1.0, ..Zoom::default() }, zoomable, (300.0, 300.0), Env::default());
    rt.frame(0.0);
    rt.touch(1, TouchPhase::Started, 100.0, 150.0, 0.0);
    rt.touch(2, TouchPhase::Started, 200.0, 150.0, 0.01);
    assert!(rt.touching());
    for step in 1..=4 {
        let spread = 50.0 + 25.0 * step as f32;
        rt.touch(1, TouchPhase::Moved, 150.0 - spread, 150.0, 0.01 + step as f64 * 0.01);
        rt.touch(2, TouchPhase::Moved, 150.0 + spread, 150.0, 0.015 + step as f64 * 0.01);
        rt.frame(1.0 / 60.0);
    }
    rt.touch(2, TouchPhase::Ended, 300.0, 150.0, 0.1);
    rt.touch(1, TouchPhase::Moved, 10.0, 150.0, 0.11);
    rt.touch(1, TouchPhase::Ended, 10.0, 150.0, 0.12);
    rt.frame(1.0 / 60.0);
    // The spread went from 100 to 300 points; the pinch begins once it has grown by the span
    // slop (16 points), which is taken out of the first step, so the scale is 300 over 116.
    assert!((rt.state.scale - 300.0 / 116.0).abs() < 0.02, "the spread went from 100 to 300 points: {}", rt.state.scale);
    assert_eq!(rt.state.phases.first(), Some(&GesturePhase::Began));
    assert_eq!(rt.state.phases.last(), Some(&GesturePhase::Ended));
    assert_eq!(rt.state.taps, 0, "neither finger clicked what it landed on");
    assert!(!rt.touching());
    // One finger again is a tap.
    rt.touch(3, TouchPhase::Started, 150.0, 150.0, 1.0);
    rt.touch(3, TouchPhase::Ended, 150.0, 150.0, 1.05);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.taps, 1);
}
