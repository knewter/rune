//! A field that is empty and has never had the focus publishes no text run and no selection. A
//! screen reader or a tool still reads it as empty text, and fills it where it can be edited.

use std::sync::{Arc, Mutex};

use crate::model::{Node, NodeId, TreeId, TreeInfo, TreeUpdate, UpdateKind};
use crate::roles::{Action, ActionData, ActionHandler, ActionRequest, Role};

use super::adapter::{EventSink, TestSignal, TreeAdapter, next_adapter_id};
use super::context::{ActionHandlerMutex, AppContext};
use super::node::PlatformNode;
use super::wire::{
    AtspiRect, CoordType, Error, Event, Granularity, Interface, ObjectEvent, ScrollType,
    WindowBounds,
};

struct Capture(Arc<Mutex<Vec<ActionRequest>>>);

impl ActionHandler for Capture {
    fn do_action(&mut self, request: ActionRequest) {
        self.0.lock().unwrap().push(request);
    }
}

struct Rig {
    adapter: TreeAdapter,
    log: Arc<Mutex<Vec<TestSignal>>>,
    actions: Arc<Mutex<Vec<ActionRequest>>>,
}

impl Rig {
    fn new(fields: Vec<Node>) -> Self {
        let mut root = Node::new(Role::Window);
        root.set_children((1..=fields.len() as u64).map(NodeId).collect::<Vec<_>>());
        let mut nodes = vec![(NodeId(0), root)];
        nodes.extend((1..).map(NodeId).zip(fields));
        let log = Arc::new(Mutex::new(Vec::new()));
        let actions = Arc::new(Mutex::new(Vec::new()));
        let adapter = TreeAdapter::new(
            next_adapter_id(),
            &AppContext::new(None),
            EventSink::Test(Arc::clone(&log)),
            TreeUpdate {
                nodes,
                tree: Some(TreeInfo::new(NodeId(0))),
                tree_id: TreeId::ROOT,
                focus: NodeId(1),
                kind: UpdateKind::Full,
            },
            true,
            WindowBounds::default(),
            Arc::new(ActionHandlerMutex::new(Capture(Arc::clone(&actions)))),
        );
        Self { adapter, log, actions }
    }

    fn node(&self, id: u64) -> PlatformNode {
        self.adapter.platform_node(NodeId(id))
    }
}

fn field(value: Option<&str>) -> Node {
    let mut node = Node::new(Role::TextInput);
    if let Some(value) = value {
        node.set_value(value);
    }
    node.add_action(Action::SetValue);
    node
}

#[test]
fn an_empty_field_is_filled_only_where_it_can_be_edited() {
    let mut read_only = field(Some(""));
    read_only.set_read_only();
    let mut disabled = field(Some(""));
    disabled.set_disabled();
    let rig = Rig::new(vec![field(Some("")), read_only, disabled]);
    let (editable, read_only, disabled) = (rig.node(1), rig.node(2), rig.node(3));

    assert!(editable.interfaces().unwrap().contains(Interface::EditableText));
    assert!(editable.supports_editable_text().unwrap());
    assert!(!read_only.supports_editable_text().unwrap());
    assert!(!disabled.supports_editable_text().unwrap());
    assert!(!read_only.set_text_contents("not allowed").unwrap());
    assert!(!disabled.set_text_contents("not allowed").unwrap());
    assert!(editable.set_text_contents("hello").unwrap());

    let actions = rig.actions.lock().unwrap();
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].action, Action::SetValue);
    assert!(matches!(&actions[0].data, Some(ActionData::Value(v)) if v.as_ref() == "hello"));
}

#[test]
fn an_empty_field_reads_as_no_text_and_offers_no_range() {
    let mut secret = Node::new(Role::PasswordInput);
    secret.set_value("");
    secret.add_action(Action::SetValue);
    let mut read_only = field(Some(""));
    read_only.set_read_only();
    let rig = Rig::new(vec![field(Some("")), read_only, secret, field(None), field(Some("words"))]);
    let empty = rig.node(1);

    assert!(empty.supports_text().unwrap());
    assert!(rig.node(2).supports_text().unwrap());
    for (id, why) in [(3, "a password"), (4, "no value"), (5, "words with no layout")] {
        assert!(!rig.node(id).supports_text().unwrap(), "{why} must not read as empty");
    }

    assert_eq!(empty.character_count().unwrap(), 0);
    assert_eq!(empty.caret_offset().unwrap(), 0);
    assert_eq!(empty.text(0, -1).unwrap(), "");
    assert_eq!(empty.text(0, 0).unwrap(), "");
    assert!(matches!(empty.text(1, -1), Err(Error::IndexOutOfRange)));
    assert!(matches!(empty.text(0, 1), Err(Error::IndexOutOfRange)));
    assert_eq!(empty.string_at_offset(0, Granularity::Char).unwrap(), (String::new(), 0, 0));
    assert!(empty.string_at_offset(0, Granularity::Sentence).is_err());
    assert!(empty.string_at_offset(1, Granularity::Char).is_err());
    assert_eq!(empty.offset_at_point(0, 0, CoordType::Window).unwrap(), 0);
    assert_eq!(empty.character_extents(0, CoordType::Window).unwrap(), AtspiRect::INVALID);
    assert!(empty.character_extents(1, CoordType::Window).is_err());
    assert_eq!(empty.range_extents(0, -1, CoordType::Window).unwrap(), AtspiRect::INVALID);
    assert_eq!(empty.text_attribute_value(0, "weight").unwrap(), "");
    let (attributes, start, end) = empty.text_attribute_run(0, false).unwrap();
    assert!(attributes.is_empty() && (start, end) == (0, 0));
    assert!(empty.text_attribute_run(1, false).is_err());

    assert_eq!(empty.n_selections().unwrap(), 0);
    assert_eq!(empty.selection(0).unwrap(), (-1, -1));
    assert!(!empty.set_caret_offset(0).unwrap());
    assert!(!empty.set_selection(0, 0, 0).unwrap());
    assert!(!empty.remove_selection(0).unwrap());
    assert!(!empty.scroll_substring_to(0, -1, ScrollType::Anywhere).unwrap());
    assert!(!empty.scroll_substring_to_point(0, -1, CoordType::Window, 0, 0).unwrap());
    assert!(rig.actions.lock().unwrap().is_empty());
}

#[test]
fn a_field_is_heard_filling_and_emptying() {
    let mut rig = Rig::new(vec![field(Some(""))]);
    let mut update = |nodes| {
        rig.adapter.update(TreeUpdate {
            nodes,
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
            kind: UpdateKind::Incremental,
        });
    };
    let mut run = Node::new(Role::TextRun);
    run.set_value("aé");
    run.set_character_lengths(vec![1, 2]);
    run.set_character_positions(vec![0.0, 10.0]);
    run.set_character_widths(vec![10.0, 10.0]);
    run.set_word_starts(vec![0]);
    let mut filled = field(Some("aé"));
    filled.set_children(vec![NodeId(10)]);

    update(vec![(NodeId(1), filled), (NodeId(10), run)]);
    assert!(rig.node(1).supports_text().unwrap());
    assert_eq!(rig.node(1).character_count().unwrap(), 2);
    assert_eq!(rig.node(1).text(0, -1).unwrap(), "aé");
    rig.adapter.update(TreeUpdate {
        nodes: vec![(NodeId(1), field(Some("")))],
        tree: None,
        tree_id: TreeId::ROOT,
        focus: NodeId(1),
        kind: UpdateKind::Incremental,
    });
    assert!(rig.node(1).supports_text().unwrap());
    assert_eq!(rig.node(1).text(0, -1).unwrap(), "");

    let heard: Vec<_> = rig
        .log
        .lock()
        .unwrap()
        .iter()
        .filter_map(|signal| match signal {
            TestSignal::Event(Event::Object { event, .. }) => match event {
                ObjectEvent::TextInserted { start_index, length, content } => {
                    Some(format!("+{start_index}:{length}:{content}"))
                }
                ObjectEvent::TextRemoved { start_index, length, content } => {
                    Some(format!("-{start_index}:{length}:{content}"))
                }
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert_eq!(heard, ["+0:2:aé", "-0:2:aé"]);
}
