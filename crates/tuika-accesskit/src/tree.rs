//! Turning a tuika [`Document`] into an AccessKit [`TreeUpdate`].
//!
//! Pure and platform-free, so it runs (and is tested) everywhere; only the
//! adapter in the crate root is Unix-only.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use accesskit::{Action, Live, Node, NodeId, Role, Toggled, TreeId, TreeInfo, TreeUpdate};
use tuika::access::{self, Document};

/// The window node every tree hangs from.
pub const ROOT: NodeId = NodeId(0);

/// What the bridge remembers about a node it published, so a platform action
/// aimed at it can be turned back into input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Published {
    /// The node as tuika recorded it, or `None` for text read from cells.
    pub node: Option<access::Node>,
    /// Its parent in the published tree.
    pub parent: NodeId,
}

/// Builds AccessKit trees from tuika documents, one frame at a time.
///
/// Node identity is what lets a screen reader follow focus from frame to
/// frame, so it has to survive repaints:
///
/// - a node with an [`id`](tuika::access::Node#structfield.id) keeps it;
/// - a member of a set (a list item, a tab) is keyed by its parent, its role,
///   and its position in the set, so the selection can move without the
///   items changing identity;
/// - anything else is keyed by its parent, its role, and its label, with an
///   occurrence count to tell repeats apart. Changing the label makes a new
///   node, which is what a screen reader expects of changed text.
#[derive(Debug)]
pub struct TreeBuilder {
    title: String,
    published: HashMap<NodeId, Published>,
}

impl TreeBuilder {
    /// A builder whose root window is named `title`.
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            published: HashMap::new(),
        }
    }

    /// What was published for `id` in the last [`build`](Self::build).
    pub fn published(&self, id: NodeId) -> Option<&Published> {
        self.published.get(&id)
    }

    /// The complete tree for one frame.
    ///
    /// Focus goes to the node tuika marked focused. Failing that, to the
    /// selected item of the last set painted (a runner's root context is
    /// unfocused, so a lone `SelectList` reports its selection but no focus),
    /// and failing that to the window itself.
    pub fn build(&mut self, document: &Document) -> TreeUpdate {
        self.published.clear();
        let mut nodes: Vec<(NodeId, Node)> = Vec::new();
        let mut children: HashMap<NodeId, Vec<NodeId>> = HashMap::new();
        let mut seen: HashMap<u64, usize> = HashMap::new();
        // Open containers as (depth, id), innermost last.
        let mut open: Vec<(usize, NodeId)> = Vec::new();
        let mut focused = None;
        let mut selected = None;

        for line in document.lines() {
            while open.last().is_some_and(|&(depth, _)| depth >= line.depth) {
                open.pop();
            }
            let parent = open.last().map_or(ROOT, |&(_, id)| id);
            let id = identity(parent, line, &mut seen);
            let node = match &line.node {
                Some(recorded) => {
                    if recorded.focused {
                        focused = Some(id);
                    }
                    if recorded.selected && takes_focus(recorded.role) {
                        selected = Some(id);
                    }
                    if recorded.role.is_container() {
                        open.push((line.depth, id));
                    }
                    convert(recorded)
                }
                None => {
                    let mut node = Node::new(Role::Label);
                    node.set_label(line.text.clone());
                    node
                }
            };
            children.entry(parent).or_default().push(id);
            nodes.push((id, node));
            self.published.insert(
                id,
                Published {
                    node: line.node.clone(),
                    parent,
                },
            );
        }

        for (id, node) in &mut nodes {
            if let Some(kids) = children.remove(id) {
                node.set_children(kids);
            }
        }
        let mut root = Node::new(Role::Window);
        root.set_label(self.title.clone());
        root.set_children(children.remove(&ROOT).unwrap_or_default());
        nodes.insert(0, (ROOT, root));

        TreeUpdate {
            nodes,
            tree: Some(TreeInfo::new(ROOT)),
            tree_id: TreeId::ROOT,
            focus: focused.or(selected).unwrap_or(ROOT),
        }
    }
}

fn identity(parent: NodeId, line: &access::Line, seen: &mut HashMap<u64, usize>) -> NodeId {
    let mut hasher = DefaultHasher::new();
    match &line.node {
        Some(node) => match (node.id, node.position) {
            // A host identity is global: the node may move between parents.
            (Some(id), _) => ("id", id).hash(&mut hasher),
            (None, Some((index, _))) => {
                (parent.0, role_key(node.role), "at", index).hash(&mut hasher);
            }
            (None, None) => (parent.0, role_key(node.role), &node.label).hash(&mut hasher),
        },
        None => (parent.0, "text", &line.text).hash(&mut hasher),
    }
    let key = hasher.finish();
    let occurrence = seen.entry(key).or_default();
    *occurrence += 1;
    let mut hasher = DefaultHasher::new();
    (key, *occurrence).hash(&mut hasher);
    // 0 is the root.
    NodeId(hasher.finish().max(1))
}

fn role_key(role: access::Role) -> String {
    format!("{role:?}")
}

/// Roles whose selected member is where the user is, when nothing has focus.
fn takes_focus(role: access::Role) -> bool {
    matches!(
        role,
        access::Role::ListItem | access::Role::Tab | access::Role::TreeItem | access::Role::Row
    )
}

/// The AccessKit role for a tuika role.
pub fn role(role: access::Role) -> Role {
    use access::Role as R;
    match role {
        R::Heading => Role::Heading,
        R::Button => Role::Button,
        R::Checkbox => Role::CheckBox,
        R::Radio => Role::RadioButton,
        R::Link => Role::Link,
        R::Image => Role::Image,
        R::TextInput => Role::TextInput,
        R::ProgressBar => Role::ProgressIndicator,
        R::Status => Role::Status,
        R::Alert => Role::Alert,
        R::List => Role::ListBox,
        R::ListItem => Role::ListBoxOption,
        R::TabList => Role::TabList,
        R::Tab => Role::Tab,
        R::Table => Role::Table,
        R::Row => Role::Row,
        R::Tree => Role::Tree,
        R::TreeItem => Role::TreeItem,
        R::Dialog => Role::Dialog,
        R::Group => Role::Group,
        // `Text`, and any role a later tuika adds.
        _ => Role::Label,
    }
}

fn convert(recorded: &access::Node) -> Node {
    let mut node = Node::new(role(recorded.role));
    if !recorded.label.is_empty() {
        node.set_label(recorded.label.clone());
    }
    if let Some(value) = &recorded.value {
        node.set_value(value.clone());
    }
    if let Some(level) = recorded.level {
        node.set_level(usize::from(level));
    }
    if let Some((index, count)) = recorded.position {
        node.set_position_in_set(index);
        node.set_size_of_set(count);
    }
    if takes_focus(recorded.role) {
        node.set_selected(recorded.selected);
        node.add_action(Action::Focus);
        node.add_action(Action::Click);
    }
    if let Some(checked) = recorded.checked {
        node.set_toggled(if checked {
            Toggled::True
        } else {
            Toggled::False
        });
    }
    if let Some(expanded) = recorded.expanded {
        node.set_expanded(expanded);
    }
    if recorded.disabled {
        node.set_disabled();
    }
    if recorded.busy {
        node.set_busy();
    }
    match recorded.role {
        access::Role::Status => node.set_live(Live::Polite),
        access::Role::Alert => node.set_live(Live::Assertive),
        access::Role::Button
        | access::Role::Checkbox
        | access::Role::Radio
        | access::Role::Link
        | access::Role::TextInput => {
            node.add_action(Action::Focus);
            node.add_action(Action::Click);
        }
        _ => {}
    }
    node
}

#[cfg(test)]
mod tests {
    use super::*;
    use tuika::Theme;
    use tuika::access::{Role as R, Semantic};
    use tuika::components::{SelectList, SelectState, Text};
    use tuika::geometry::{Rect, Size};
    use tuika::text::Line;
    use tuika::view::{View, view_fn};

    fn list(selected: usize) -> impl View {
        let mut state = SelectState::new();
        state.select(Some(selected));
        let rows = ["Haiku", "Sonnet", "Opus"].map(Line::from).to_vec();
        SelectList::new(rows, &state)
    }

    fn build(builder: &mut TreeBuilder, view: &dyn View) -> TreeUpdate {
        builder.build(&access::read(view, 20, 3, &Theme::default()))
    }

    fn label(update: &TreeUpdate, id: NodeId) -> Option<String> {
        update
            .nodes
            .iter()
            .find(|(node_id, _)| *node_id == id)
            .and_then(|(_, node)| node.label().map(str::to_owned))
    }

    #[test]
    fn a_list_becomes_a_listbox_under_the_window_with_the_selection_focused() {
        let mut builder = TreeBuilder::new("App");
        let update = build(&mut builder, &list(1));
        let (_, root) = &update.nodes[0];
        assert_eq!(root.role(), Role::Window);
        assert_eq!(root.label(), Some("App"));
        let listbox = root.children()[0];
        let (_, list_node) = update.nodes.iter().find(|(id, _)| *id == listbox).unwrap();
        assert_eq!(list_node.role(), Role::ListBox);
        assert_eq!(list_node.children().len(), 3);
        assert_eq!(label(&update, update.focus).as_deref(), Some("Sonnet"));
        let (_, focused) = update
            .nodes
            .iter()
            .find(|(id, _)| *id == update.focus)
            .unwrap();
        assert_eq!(focused.position_in_set(), Some(2));
        assert_eq!(focused.size_of_set(), Some(3));
        assert_eq!(focused.is_selected(), Some(true));
    }

    #[test]
    fn items_keep_their_identity_as_the_selection_moves() {
        let mut builder = TreeBuilder::new("App");
        let first = build(&mut builder, &list(0));
        let second = build(&mut builder, &list(2));
        let ids = |update: &TreeUpdate| update.nodes.iter().map(|(id, _)| *id).collect::<Vec<_>>();
        assert_eq!(ids(&first), ids(&second));
        assert_ne!(first.focus, second.focus);
        assert_eq!(label(&second, second.focus).as_deref(), Some("Opus"));
    }

    #[test]
    fn a_host_id_survives_a_label_change() {
        let mut builder = TreeBuilder::new("App");
        let counter = |n: u32| {
            Semantic::new(Text::raw(format!("{n}")))
                .role(R::Button)
                .label(format!("Count {n}"))
                .id(9)
        };
        let a = build(&mut builder, &counter(1));
        let b = build(&mut builder, &counter(2));
        assert_eq!(a.nodes[1].0, b.nodes[1].0);
        assert_eq!(label(&b, b.nodes[1].0).as_deref(), Some("Count 2"));
    }

    #[test]
    fn unlabelled_text_is_published_as_labels_and_repeats_stay_distinct() {
        let view = view_fn(
            |_, _| Size::new(10, 2),
            |area, surface, _| {
                surface.set_string(area.x, area.y, "same", Default::default());
                surface.set_string(area.x, area.y + 1, "same", Default::default());
            },
        );
        let mut builder = TreeBuilder::new("App");
        let update = builder.build(&access::read(&view, 10, 2, &Theme::default()));
        assert_eq!(update.nodes.len(), 3);
        assert_ne!(update.nodes[1].0, update.nodes[2].0);
        assert_eq!(update.nodes[1].1.role(), Role::Label);
        assert_eq!(update.focus, ROOT);
        let _ = Rect::ZERO;
    }

    #[test]
    fn statuses_and_alerts_are_live_regions() {
        assert_eq!(
            convert(&access::Node::new(R::Status, "Saved")).live(),
            Some(Live::Polite)
        );
        assert_eq!(
            convert(&access::Node::new(R::Alert, "Failed")).live(),
            Some(Live::Assertive)
        );
    }
}
