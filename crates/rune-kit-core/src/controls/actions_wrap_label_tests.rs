use rune::{Cx, Env, Runtime, col};

use super::*;

const LONG: &str = "Always lease this screen to this agent";

fn button_rect(wrap: bool, label: &'static str) -> [f32; 4] {
    // A view is a `fn`, so what it draws is its state.
    let mut rt = Runtime::new(
        (wrap, label),
        |&(wrap, label): &(bool, &'static str), _: &mut Cx<(bool, &'static str)>| {
            let k = Kit::neutral(true);
            // The root fills the window; the column inside it is 160 wide.
            col().child(col().w(160.0).child(Button::new(label).wrap_label(wrap).build(&k).key("b")))
        },
        (400.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some("b")).expect("button").rect
}

fn control_height() -> f32 {
    Kit::neutral(true).button_metrics(ControlSize::Regular).height
}

#[test]
fn a_wrapping_button_stays_in_its_column_and_grows_taller() {
    let r = button_rect(true, LONG);
    assert!(r[2] <= 160.0 + 0.5, "button is {} wide in a 160 column", r[2]);
    assert!(r[3] > control_height() + 1.0, "button is {} tall, expected two or more lines", r[3]);
}

#[test]
fn a_button_without_wrap_label_keeps_its_fixed_height() {
    let r = button_rect(false, LONG);
    assert_eq!(r[3], control_height());
}

#[test]
fn a_short_label_in_a_wrapping_button_is_the_control_height() {
    let r = button_rect(true, "Save");
    assert!((r[3] - control_height()).abs() < 0.01, "button is {} tall", r[3]);
}
