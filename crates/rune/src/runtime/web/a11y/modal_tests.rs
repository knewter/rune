//! A dialog's modality in the web mirror: an open modal `dialog` or `alertdialog` carries
//! `md` (`aria-modal="true"`) exactly when AccessKit's node for it is modal, and a popup
//! widget opened modally (`menu`) never does.

use serde_json::Value;

use crate::runtime::web_a11y::A11yMirror;
use crate::{Cx, El, Env, Runtime, col, row};

fn items_json<S: 'static>(rt: &Runtime<S>) -> Vec<Value> {
    serde_json::from_str(&rt.a11y_json()).expect("valid a11y_json")
}

fn find_key<'a>(items: &'a [Value], key: &str) -> Option<&'a Value> {
    let suffix = format!("/{key}");
    items.iter().find(|v| v["p"].as_str().is_some_and(|p| p.ends_with(&suffix)))
}

fn accesskit_modal<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<bool> {
    let tree = rt.accessibility_tree();
    tree.nodes.iter().find(|(_, n)| n.author_id() == Some(key)).map(|(_, n)| n.is_modal())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Open { None, Dialog, Alert, Menu }

struct State { open: Open }

fn close(s: &mut State) { s.open = Open::None; }

fn view(s: &State, _: &mut Cx<State>) -> El {
    let mut root = col().w_full().gap(4.0).child(
        row().key("behind").role("button").label("Behind").size(80.0, 28.0).on_press(|_: &mut State| {}),
    );
    let button = |key: &'static str, label: &'static str| {
        row().key(key).role("button").label(label).size(80.0, 28.0).on_press(close)
    };
    root = match s.open {
        Open::None => root,
        Open::Dialog => root.child(
            col().key("dlg").role("dialog").label("Rename").modal(true, close).child(button("dlg-ok", "Done")),
        ),
        Open::Alert => root.child(
            col().key("alert").role("alertdialog").label("Delete?").modal(false, close).child(button("alert-ok", "Delete")),
        ),
        Open::Menu => root.child(
            col().key("menu").role("menu").label("More").modal(true, close).child(
                row().key("menu-item").role("menuitem").label("Copy").size(80.0, 28.0).on_press(close),
            ),
        ),
    };
    root
}

#[test]
fn an_open_modal_dialog_says_it_is_modal_as_accesskit_does() {
    let mut rt = Runtime::new(State { open: Open::None }, view, (480.0, 400.0), Env::default());
    rt.frame(0.0);
    let mut mirror = A11yMirror::default();
    let _ = rt.core().web_a11y_patch(&mut mirror).expect("initial patch");
    assert!(items_json(&rt).iter().all(|v| v.get("md").is_none()), "nothing is modal while closed");

    for (open, key, role) in [(Open::Dialog, "dlg", "dialog"), (Open::Alert, "alert", "alertdialog")] {
        rt.update(|s, _| s.open = open);
        rt.frame(0.0);
        let items = items_json(&rt);
        let item = find_key(&items, key).unwrap_or_else(|| panic!("{key} is mirrored: {items:?}"));
        assert_eq!(item["o"], role, "{key}'s role: {item}");
        assert_eq!(item["md"], true, "{key} is modal in the mirror: {item}");
        assert_eq!(accesskit_modal(&rt, key), Some(true), "{key} is modal in AccessKit's tree");
        let patch = rt.core().web_a11y_patch(&mut mirror).expect("open patch").to_owned();
        assert!(patch.contains("\"md\":true"), "the patch that opens {key} carries md: {patch}");
        rt.update(|s, _| s.open = Open::None);
        rt.frame(0.0);
        let _ = rt.core().web_a11y_patch(&mut mirror);
    }
}

#[test]
fn a_modally_opened_menu_is_never_aria_modal() {
    let mut rt = Runtime::new(State { open: Open::Menu }, view, (480.0, 400.0), Env::default());
    rt.frame(0.0);
    let items = items_json(&rt);
    if let Some(menu) = find_key(&items, "menu") {
        assert!(menu.get("md").is_none(), "a menu is not aria-modal: {menu}");
    }
    assert_ne!(accesskit_modal(&rt, "menu"), Some(true), "nor is it modal in AccessKit's tree");
}
