//! What a reader hears of a text: none of the bytes that only shape how it draws (inline code's
//! narrow-space padding, isolate marks, any bidirectional format character), while each
//! character a reader moves to still names the drawn bytes it stands for.

use rune_a11y::{NodeId, Role};

use super::text::{byte_at, runs::position};
use crate::{Cx, Direction, El, Env, Runtime, col, text};

/// "Run `npm i` now" as Markdown draws it: the code inside two narrow no-break spaces and an
/// LRI .. PDI each side, the padding uncopied, and the code isolated once more.
const CONTENT: &str = "Run \u{202f}\u{202f}\u{2066}npm i\u{2069}\u{202f}\u{202f} now";
const HEARD: &str = "Run npm i now";

fn view(selectable: &bool, _: &mut Cx<bool>) -> El {
    col().size(400.0, 100.0).child(
        text(CONTENT).key("t").selectable(*selectable).uncopied(4..13).uncopied(18..27).isolate(13..18, Direction::Ltr),
    )
}

fn marked(s: &str) -> bool {
    s.chars().any(|c| matches!(c, '\u{202f}' | '\u{200e}' | '\u{200f}' | '\u{061c}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
}

#[test]
fn a_text_is_named_without_its_padding_or_bidi_marks() {
    for selectable in [false, true] {
        let mut rt = Runtime::new(selectable, view, (400.0, 100.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let tree = rt.accessibility_tree();
        let (_, n) = tree.nodes.iter().find(|(_, n)| n.author_id() == Some("t")).expect("the text is in the tree");
        let said = n.label().or_else(|| n.value()).unwrap_or_default();
        assert_eq!(said, HEARD, "selectable {selectable}");
    }
}

#[test]
fn a_selectable_texts_runs_say_its_words_and_still_point_at_its_drawn_bytes() {
    let mut rt = Runtime::new(true, view, (400.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let tree = rt.accessibility_tree();
    let (_, t) = tree.nodes.iter().find(|(_, n)| n.author_id() == Some("t")).expect("the text is in the tree");
    let node = |id: NodeId| tree.nodes.iter().find(|(k, _)| *k == id).map(|(_, n)| n).expect("child in the tree");
    let runs: Vec<_> = t.children().iter().map(|&c| node(c)).filter(|n| n.role() == Role::TextRun).collect();
    assert!(!runs.is_empty(), "a selectable text publishes its runs");
    let mut said = String::new();
    for r in &runs {
        let value = r.value().unwrap_or_default();
        assert!(!marked(value), "a run says marks: {value:?}");
        let lengths: usize = r.character_lengths().iter().map(|&l| usize::from(l)).sum();
        assert_eq!(lengths, value.len(), "a run's characters cover its value {value:?}");
        assert_eq!(r.character_positions().map_or(0, <[f32]>::len), r.character_lengths().len());
        assert_eq!(r.character_widths().map_or(0, <[f32]>::len), r.character_lengths().len());
        said.push_str(value);
    }
    assert_eq!(said, HEARD);

    // A reader's character 4 is the code's "n" and character 9 the space after it: they map to
    // the drawn bytes there, past the padding and marks, and back again.
    let i = rt.tree.walk_nodes().find_map(|(i, n)| (n.key.as_deref() == Some("t")).then_some(i)).unwrap();
    let content = rt.tree.node(i).text_spec().unwrap().content.clone();
    let (_, lines) = rt.core().a11y_lines(i).expect("its lines");
    assert_eq!(lines.len(), 1, "one line");
    let n_at = content.find("npm").unwrap();
    let after = content.find(" now").unwrap();
    assert_eq!(byte_at(&lines, 0, 4), Some(n_at), "character 4 is the drawn n");
    assert_eq!(byte_at(&lines, 0, 9), Some(after), "character 9 is the drawn space after the code");
    assert_eq!(position(&lines, n_at), Some((0, 4)));
    assert_eq!(position(&lines, after), Some((0, 9)));
    assert_eq!(position(&lines, content.len()), Some((0, HEARD.chars().count())));
    assert_eq!(byte_at(&lines, 0, HEARD.chars().count()), Some(content.len()));
}
