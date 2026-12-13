//! `selected_field` reads each field's edit as it is now, through the per-commit field index:
//! a focus or a selection that changed since the commit is never answered from the commit.

use crate::{Cx, El, Env, Runtime, TextEdit, TextStyle, col, text_input};

struct S {
    edit: TextEdit,
}

fn view(s: &S, _: &mut Cx<S>) -> El {
    col().size(240.0, 60.0).child(
        text_input(&s.edit, TextStyle::new(16.0, 400.0))
            .key("field")
            .size(220.0, 40.0)
            .on_edit(|s: &mut S| &mut s.edit),
    )
}

#[test]
fn a_field_selection_changed_between_reads_in_one_commit_is_read_fresh() {
    let mut rt = Runtime::new(S { edit: TextEdit::new("hello world") }, view, (240.0, 60.0), Env::new(true, 1.0));
    rt.frame(0.0);
    while rt.frame(1.0 / 60.0) {}
    let commit = rt.core().commit.commit_gen();
    let field = rt.core().tree.nodes.iter().position(|n| n.input.is_some()).expect("the field");
    assert!(rt.core().tree.fresh_input_indices().is_some(), "the read goes through the field index");
    assert_eq!(rt.core().selected_field(&rt.core().tree.nodes), None, "unfocused, nothing selected");

    // The node's edit changes in place, as a focus sync does, with no commit between the reads.
    let set = |rt: &mut Runtime<S>, focused: bool, a: usize, b: usize| {
        let core = rt.core_mut();
        let input = core.tree.nodes[field].input_mut().expect("the field's input");
        input.edit.focused = focused;
        input.edit.set_selection(a, b);
    };
    set(&mut rt, true, 0, 5);
    assert_eq!(rt.core().selected_field(&rt.core().tree.nodes), Some(field));
    set(&mut rt, true, 3, 3);
    assert_eq!(rt.core().selected_field(&rt.core().tree.nodes), None, "a caret is no selection");
    set(&mut rt, true, 6, 11);
    assert_eq!(rt.core().selected_field(&rt.core().tree.nodes), Some(field));
    set(&mut rt, false, 6, 11);
    assert_eq!(rt.core().selected_field(&rt.core().tree.nodes), None, "an unfocused field holds none");
    assert_eq!(rt.core().commit.commit_gen(), commit, "every read was within one commit");
    assert!(rt.core().tree.fresh_input_indices().is_some());
}
