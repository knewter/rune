//! The caret's blink: its half-second phases, the idle limit, and what restarts the cycle.
use super::*;

#[test]
fn shows_then_hides_each_half_second() {
    let at = |t: f64| phase_at(t);
    assert!(at(0.0).shown);
    assert!(at(0.49).shown);
    assert!(!at(0.5).shown, "off at the half");
    assert!(!at(0.99).shown);
    assert!(at(1.0).shown);
    assert!((at(0.2).wake.unwrap() - 0.3).abs() < 1e-9, "wakes at the next change");
    assert!(!at(0.5 - 1e-9).shown, "a wake landing a hair early counts as arrived");
}

#[test]
fn stops_on_after_idle() {
    let last = phase_at(IDLE - 0.1);
    assert!((last.wake.unwrap() - 0.1).abs() < 1e-9, "the last wake lands at the idle limit");
    let idle = phase_at(IDLE);
    assert!(idle.shown && idle.wake.is_none());
}

#[test]
fn a_change_restarts_the_cycle() {
    let mut b = CaretBlink::default();
    let mut edit = crate::TextEdit::new("ab");
    edit.focused = true;
    assert!(b.phase("f", &edit, 10.0, true).shown);
    assert!(!b.phase("f", &edit, 10.6, true).shown);
    edit.set_caret(1);
    let p = b.phase("f", &edit, 10.7, true);
    assert!(p.shown, "moving the caret shows it");
    assert!((p.wake.unwrap() - HALF).abs() < 1e-9);
    assert!(b.phase("g", &edit, 11.3, true).shown, "another field starts on");
    assert!(b.phase("g", &edit, 20.0, false).shown, "held still while it can't blink");
    assert!(b.phase("g", &edit, 20.1, true).shown, "and starts on when it can again");
}

#[test]
fn a_caret_no_paint_drew_comes_back_on() {
    let mut b = CaretBlink::default();
    let mut edit = crate::TextEdit::new("ab");
    edit.focused = true;
    b.begin_paint();
    assert!(b.phase("f", &edit, 0.0, true).shown);
    b.begin_paint();
    assert!(!b.phase("f", &edit, 0.6, true).shown, "off while each paint draws it");
    b.begin_paint();
    // This paint draws no caret: its window went inactive.
    b.begin_paint();
    let back = b.phase("f", &edit, 0.7, true);
    assert!(back.shown, "on again the moment it is drawn");
    assert!((back.wake.unwrap() - HALF).abs() < 1e-9, "for a full half second");
}
