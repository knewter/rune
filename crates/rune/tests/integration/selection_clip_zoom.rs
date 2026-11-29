//! The selection's clip and its line boxes are one space in a zoomed page: a view that keeps
//! its handles to the clip (`Cx::selection_clip`) compares them with the boxes
//! (`Cx::selection_rects`), which are layout points. The clip was the glass's, so under an
//! ancestor's `El::scale` every box fell outside it and no handle drew.
use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, ScrollSpec, TextStyle, col, text};
use std::cell::RefCell;

thread_local! {
    static READ: RefCell<(Vec<[f32; 4]>, Option<[f32; 4]>)> = RefCell::new((Vec::new(), None));
}

struct S {
    zoom: f32,
}

fn view(s: &S, cx: &mut Cx<S>) -> El {
    let (boxes, clip) = (cx.selection_rects(), cx.selection_clip());
    READ.with(|r| *r.borrow_mut() = (boxes, clip));
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    col().w_full().h_full().padding(40.0).child(
        col().key("page").w(300.0).scale(s.zoom).child(
            col().key("viewport").w_full().h(120.0).scroll(ScrollSpec { stick_bottom: false }).padding(12.0).child(
                text("the words selected in a zoomed page, which a handle hangs under".to_owned())
                    .key("words")
                    .font(style)
                    .w_full()
                    .wrap()
                    .selectable(true),
            ),
        ),
    )
}

fn read_at(zoom: f32) -> (Vec<[f32; 4]>, [f32; 4]) {
    let mut rt = Runtime::new(S { zoom }, view, (600.0, 400.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let e = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("words")).unwrap();
    let (x, y) = (e.rect[0] + 4.0, e.rect[1] + 4.0);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Command('a'), mods: Mods { cmd: true, ..Mods::default() } });
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    let (boxes, clip) = READ.with(|r| r.borrow().clone());
    (boxes, clip.expect("a selection has a clip"))
}

/// The viewport's box in layout points: inside 40 points of padding, 300 wide and 120 tall,
/// wherever the page's zoom draws it on the glass.
const VIEWPORT: [f32; 4] = [40.0, 40.0, 340.0, 160.0];

#[test]
fn a_zoomed_pages_selection_clip_is_its_viewport_in_layout_points() {
    for zoom in [1.0, 1.65, 0.8] {
        let (boxes, clip) = read_at(zoom);
        assert!(!boxes.is_empty(), "at {zoom}: the words are selected");
        let near = clip.iter().zip(VIEWPORT).all(|(a, b)| (a - b).abs() < 0.5);
        assert!(near, "at {zoom}: the clip {clip:?} is the viewport {VIEWPORT:?}, the space the boxes are in");
        for b in &boxes {
            let inside = b[0] >= clip[0] - 0.5 && b[1] >= clip[1] - 0.5
                && b[0] + b[2] <= clip[2] + 0.5 && b[1] + b[3] <= clip[3] + 0.5;
            assert!(inside, "at {zoom}: box {b:?} lies inside the clip {clip:?} it shows in");
        }
    }
}
