use rune::{Color, Cx, El, Env, Key, KeyEvent, Mods, Runtime, SystemAccent, TextEdit, col};
use rune_kit::*;

fn view(s: &TextEdit, cx: &mut Cx<TextEdit>) -> El {
    let k = Kit::neutral(cx.system_dark());
    let mut layers = Vec::new();
    let body = col().gap(8.0).items_start()
        .child(Button::new("Button").on_press(|_: &mut TextEdit| {}).build(&k))
        .child(IconButton::new(k.glyph.copy).on_press(|_: &mut TextEdit| {}).build(&k))
        .child(Switch::new(true).label("Switch").build(&k))
        .child(Checkbox::new(false).label("Checkbox").build(&k))
        .child(RadioGroup::new().item(RadioItem::new("Radio", true)).build(&k))
        .child(SegmentedControl::new(&["One", "Two"], Some(0)).build(&k))
        .child(Select::new("select", &["One", "Two"]).current(Some("One")).build(&k, &mut layers))
        .child(Slider::new("slider", 0.5).build(&k))
        .child(TextInput::new(s).on_edit(|s: &mut TextEdit| s).build(&k));
    root(body, layers)
}

/// Each control draws its own ring, so none adds the default one in the system focus colour.
#[test]
fn kit_controls_draw_one_ring_their_own() {
    let mut rt = Runtime::new(TextEdit::new(""), view, (400.0, 600.0), Env::new(true, 1.0));
    rt.set_tab_visits_controls(true);
    let pink = Color { r: 1.0, g: 0.0, b: 0.5, a: 1.0 };
    rt.set_system_accent(SystemAccent::new(pink, pink));
    rt.frame(0.0);
    let default_ring = pink.alpha(0.5).premul(1.0);
    let mut stops = Vec::new();
    for _ in 0..12 {
        rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
        rt.frame(0.0);
        let Some(at) = rt.elements().into_iter().find(|e| e.focused).map(|e| e.path) else { continue };
        assert!(!rt.instances.iter().any(|i| i.border == default_ring), "{at} drew the default ring");
        if !stops.contains(&at) { stops.push(at); }
    }
    assert!(stops.len() >= 8, "Tab visited {stops:?}");
}

/// Every kit control's keyboard ring sits on or inside the edge of the element it is drawn on,
/// so a parent that clips (a scroll view, a card, a sheet) can't cut it off: the ring's rect is
/// the rect of the element it is drawn on (the focused control, its frame or a part of it),
/// never grown past it.
#[test]
fn kit_rings_sit_inside_their_control() {
    let mut rt = Runtime::new(TextEdit::new(""), view, (400.0, 600.0), Env::new(true, 1.0));
    rt.set_tab_visits_controls(true);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    // A stroke with no fill: a ring, a border or an outline.
    let strokes = |rt: &Runtime<TextEdit>| -> Vec<([f32; 4], [f32; 4])> {
        rt.instances.iter()
            .filter(|i| i.params[1] == rune::render::KIND_RECT && i.fill == [0.0; 4] && i.border[3] > 0.0 && i.params[0] >= 1.0)
            .map(|i| (i.rect, i.border))
            .collect()
    };
    let unfocused = strokes(&rt);
    let mut seen = Vec::new();
    for _ in 0..14 {
        rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(0.0);
        let els = rt.elements();
        let Some(focused) = els.iter().find(|e| e.focused) else { continue };
        // What focus drew: the strokes a frame with nothing focused has not.
        let rings: Vec<[f32; 4]> = strokes(&rt).into_iter().filter(|s| !unfocused.contains(s)).map(|s| s.0).collect();
        assert!(!rings.is_empty(), "{} shows no ring", focused.path);
        let at = els.iter().position(|e| e.focused).expect("focused");
        // Whether `a` is `b` or holds it.
        let holds = |a: usize, b: usize| {
            let mut n = Some(b);
            while let Some(i) = n {
                if i == a { return true; }
                n = els[i].parent;
            }
            false
        };
        for r in rings {
            // The element the ring is drawn on: the control, the frame around it, or a part of it.
            let on = els.iter().enumerate().find(|(i, e)| (holds(*i, at) || holds(at, *i)) && (0..4).all(|n| (e.rect[n] - r[n]).abs() < 0.5));
            assert!(on.is_some(), "{}: ring {r:?} stands outside the element it is drawn on", focused.path);
        }
        if !seen.contains(&focused.path) { seen.push(focused.path.clone()); }
    }
    assert!(seen.len() >= 9, "Tab visited {seen:?}");
}
