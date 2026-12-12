use super::*;
use crate::el::text;

/// Three hundred rows of text in a scroll, under a view that reads the selection's boxes (as a
/// selection toolbar does) while nothing is selected and no field is focused.
fn view(_: &(), cx: &mut Cx<()>) -> El {
    let _ = cx.selection_rects();
    let rows = col().key("rows").w_full().children((0..300).map(|k| {
        crate::row().key(format!("r{k}")).w_full().h(20.0).child(text(format!("Row {k}")))
    }));
    col().size(200.0, 200.0).child(col().key("scroll").size(200.0, 200.0).scroll(crate::ScrollSpec { stick_bottom: false }).child(rows))
}

#[test]
fn a_scroll_under_a_selection_read_walks_no_ancestors_for_rows_with_no_field() {
    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    crate::runtime::paint::exit_mask::walks::take();
    rt.update(|_, tx| tx.scroll_to("scroll", 0.0, 2_000.0));
    for _ in 0..60 {
        rt.frame(1.0 / 60.0);
    }
    let walks = crate::runtime::paint::exit_mask::walks::take();
    assert!(walks < 300, "sixty frames of scroll walked {walks} nodes' ancestors");
}
