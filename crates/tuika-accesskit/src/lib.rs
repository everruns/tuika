//! Platform accessibility for [`tuika`] applications, through
//! [AccessKit](https://accesskit.dev).
//!
//! tuika's screen-reader mode speaks through the terminal. This crate takes the
//! other road: it publishes every frame to the desktop's accessibility tree, so
//! a screen reader such as Orca reads a tuika app the way it reads a native one —
//! a list box with options, which option is selected, where focus is — and can
//! act on it.
//!
//! ```no_run
//! use std::sync::Arc;
//! use tuika::prelude::*;
//! use tuika_accesskit::AccessKitBridge;
//!
//! let runner = Runner::new(RunnerConfig::default())
//!     .with_access_bridge(Arc::new(AccessKitBridge::new("My app")));
//! # let _ = runner;
//! ```
//!
//! # Platforms
//!
//! A terminal application has no window of its own, so it can only use an
//! adapter that does not need one: AT-SPI, on Linux and the BSDs. Elsewhere the
//! bridge is inert — attaching it is harmless, so hosts need no `cfg`. It also
//! reaches only the local desktop: over SSH or in a container, tuika's
//! screen-reader mode is the way in.
//!
//! # Focus
//!
//! The runner turns on terminal focus reporting for an attached bridge and the
//! bridge passes each report on as the window's focus, so the screen reader
//! leaves the app when the user switches to another window. While the terminal
//! is unfocused the bridge holds new frames back and publishes the latest when
//! focus returns: a screen reader may act on a background selection change and
//! pull the user back into the app. The bridge assumes
//! focus at start, since the app was launched from the focused terminal; a
//! terminal without focus reporting never corrects that.
//!
//! # Actions
//!
//! A screen reader's actions come back as ordinary input, through the same
//! `update` as a key press:
//!
//! - **Focus** on another member of the focused set (a list item, a tab) sends
//!   the arrow keys that move the selection there — Up/Down, or Left/Right in a
//!   tab list;
//! - **Click** does the same, then presses Enter; on the focused button, link,
//!   or field it presses Enter.
//!
//! Override that per action with [`AccessKitBridge::with_actions`].

#![cfg_attr(docsrs, feature(doc_cfg))]

mod tree;

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError, mpsc};

use accesskit::{Action, ActionRequest, NodeId, TreeUpdate};
use tuika::access::{self, AccessBridge, Document};
use tuika::live::RedrawHandle;
use tuika::{Event, Key, KeyCode};

pub use tree::{Published, ROOT, TreeBuilder, role};

/// A host override for turning a platform action into input. Return `None`
/// to fall back to the built-in mapping.
type ActionHook = dyn Fn(&ActionRequest, Option<&Published>) -> Option<Vec<Event>> + Send + Sync;

/// An [`AccessBridge`] that publishes to the platform through AccessKit.
pub struct AccessKitBridge {
    state: Mutex<State>,
    /// The last tree, for a screen reader that activates mid-run.
    latest: Arc<Mutex<Option<TreeUpdate>>>,
    requests: Mutex<mpsc::Receiver<ActionRequest>>,
    waker: Arc<Mutex<Option<RedrawHandle>>>,
    actions: Option<Box<ActionHook>>,
}

struct State {
    builder: TreeBuilder,
    published: Option<TreeUpdate>,
    /// The last tree built while the terminal was unfocused, held back.
    held: Option<TreeUpdate>,
    terminal_focused: bool,
    pending: VecDeque<Event>,
    #[cfg(all(unix, not(target_os = "macos")))]
    adapter: accesskit_unix::Adapter,
}

impl fmt::Debug for AccessKitBridge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccessKitBridge").finish_non_exhaustive()
    }
}

impl AccessKitBridge {
    /// A bridge whose window is named `title` — what the screen reader says
    /// when focus enters the app.
    pub fn new(title: impl Into<String>) -> Self {
        let latest = Arc::new(Mutex::new(None));
        let waker = Arc::new(Mutex::new(None));
        let (sender, requests) = mpsc::channel();
        #[cfg(not(all(unix, not(target_os = "macos"))))]
        drop(sender);
        Self {
            state: Mutex::new(State {
                builder: TreeBuilder::new(title),
                published: None,
                held: None,
                terminal_focused: true,
                pending: VecDeque::new(),
                #[cfg(all(unix, not(target_os = "macos")))]
                adapter: platform::adapter(latest.clone(), sender, waker.clone()),
            }),
            latest,
            requests: Mutex::new(requests),
            waker,
            actions: None,
        }
    }

    /// Decide what input a platform action becomes, before the built-in
    /// mapping. `target` is what was published for the node the action names,
    /// when it is still in the tree. Return `None` to use the default.
    pub fn with_actions(
        mut self,
        hook: impl Fn(&ActionRequest, Option<&Published>) -> Option<Vec<Event>> + Send + Sync + 'static,
    ) -> Self {
        self.actions = Some(Box::new(hook));
        self
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn publish(&self, state: &mut State, update: TreeUpdate) {
        if state.published.as_ref() == Some(&update) {
            return;
        }
        *self.latest.lock().unwrap_or_else(PoisonError::into_inner) = Some(update.clone());
        #[cfg(all(unix, not(target_os = "macos")))]
        state.adapter.update_if_active(|| update.clone());
        state.published = Some(update);
    }
}

impl AccessBridge for AccessKitBridge {
    fn attach(&self, redraw: RedrawHandle) {
        *self.waker.lock().unwrap_or_else(PoisonError::into_inner) = Some(redraw);
    }

    fn frame(&self, document: &Document) {
        let mut state = self.state();
        let update = state.builder.build(document);
        if state.terminal_focused {
            self.publish(&mut state, update);
        } else {
            // Orca acts on selection changes from a window that is not
            // active, so a background repaint would pull it back into the
            // app. Hold the tree until the terminal has focus again.
            state.held = Some(update);
        }
    }

    fn terminal_focus(&self, focused: bool) {
        let mut state = self.state();
        state.terminal_focused = focused;
        #[cfg(all(unix, not(target_os = "macos")))]
        state.adapter.update_window_focus_state(focused);
        if focused && let Some(update) = state.held.take() {
            self.publish(&mut state, update);
        }
    }

    fn poll_event(&self) -> Option<Event> {
        let mut state = self.state();
        if let Some(event) = state.pending.pop_front() {
            return Some(event);
        }
        let requests: Vec<ActionRequest> = self
            .requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .try_iter()
            .collect();
        for request in requests {
            let target = state.builder.published(request.target_node).cloned();
            let events = self
                .actions
                .as_ref()
                .and_then(|hook| hook(&request, target.as_ref()))
                .unwrap_or_else(|| {
                    let focus = state.published.as_ref().map_or(ROOT, |tree| tree.focus);
                    default_events(&state.builder, &request, focus)
                });
            state.pending.extend(events);
        }
        state.pending.pop_front()
    }
}

/// The built-in mapping from a platform action to input; see the crate docs.
fn default_events(builder: &TreeBuilder, request: &ActionRequest, focus: NodeId) -> Vec<Event> {
    let press = |code| Event::Key(Key::new(code));
    let Some(target) = builder.published(request.target_node) else {
        return Vec::new();
    };
    let mut events = Vec::new();
    if request.target_node != focus {
        // Only a member of the focused node's own set can be reached by keys.
        let Some(current) = builder.published(focus) else {
            return Vec::new();
        };
        let position = |published: &Published| published.node.as_ref().and_then(|n| n.position);
        let (Some((from, _)), Some((to, _))) = (position(current), position(target)) else {
            return Vec::new();
        };
        if current.parent != target.parent {
            return Vec::new();
        }
        let horizontal = target
            .node
            .as_ref()
            .is_some_and(|node| node.role == access::Role::Tab);
        let (back, forward) = if horizontal {
            (KeyCode::Left, KeyCode::Right)
        } else {
            (KeyCode::Up, KeyCode::Down)
        };
        let step = if to > from { forward } else { back };
        events.extend((0..from.abs_diff(to)).map(|_| press(step)));
    }
    let is_tab = target
        .node
        .as_ref()
        .is_some_and(|node| node.role == access::Role::Tab);
    match request.action {
        Action::Focus => {}
        Action::Click if !is_tab => events.push(press(KeyCode::Enter)),
        Action::Click => {}
        _ => return Vec::new(),
    }
    events
}

#[cfg(all(unix, not(target_os = "macos")))]
mod platform {
    use std::sync::{Arc, Mutex, PoisonError, mpsc};

    use accesskit::{
        ActionHandler, ActionRequest, ActivationHandler, DeactivationHandler, TreeUpdate,
    };
    use accesskit_unix::Adapter;
    use tuika::live::RedrawHandle;

    pub(super) fn adapter(
        latest: Arc<Mutex<Option<TreeUpdate>>>,
        sender: mpsc::Sender<ActionRequest>,
        waker: Arc<Mutex<Option<RedrawHandle>>>,
    ) -> Adapter {
        let mut adapter = Adapter::new(Activation(latest), Actions { sender, waker }, Deactivation);
        // Launched from the focused terminal; focus reports correct it.
        adapter.update_window_focus_state(true);
        adapter
    }

    struct Activation(Arc<Mutex<Option<TreeUpdate>>>);

    impl ActivationHandler for Activation {
        fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        }
    }

    /// Runs on the adapter's thread: queue the request and wake the loop.
    struct Actions {
        sender: mpsc::Sender<ActionRequest>,
        waker: Arc<Mutex<Option<RedrawHandle>>>,
    }

    impl ActionHandler for Actions {
        fn do_action(&mut self, request: ActionRequest) {
            if self.sender.send(request).is_ok()
                && let Some(waker) = &*self.waker.lock().unwrap_or_else(PoisonError::into_inner)
            {
                waker.request();
            }
        }
    }

    struct Deactivation;

    impl DeactivationHandler for Deactivation {
        fn deactivate_accessibility(&mut self) {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use accesskit::TreeId;
    use tuika::Theme;
    use tuika::components::{SelectList, SelectState};
    use tuika::text::Line;

    fn list(selected: usize) -> Document {
        let mut state = SelectState::new();
        state.select(Some(selected));
        let rows = ["Haiku", "Sonnet", "Opus"].map(Line::from).to_vec();
        access::read(&SelectList::new(rows, &state), 20, 3, &Theme::default())
    }

    fn request(action: Action, target: NodeId) -> ActionRequest {
        ActionRequest {
            action,
            target_tree: TreeId::ROOT,
            target_node: target,
            data: None,
        }
    }

    fn keys(events: &[Event]) -> Vec<KeyCode> {
        events
            .iter()
            .map(|event| match event {
                Event::Key(key) => key.code,
                other => panic!("not a key: {other:?}"),
            })
            .collect()
    }

    #[test]
    fn focusing_another_item_moves_the_selection_there_by_keys() {
        let mut builder = TreeBuilder::new("App");
        let update = builder.build(&list(0));
        let opus = update.nodes.last().unwrap().0;
        let events = default_events(&builder, &request(Action::Focus, opus), update.focus);
        assert_eq!(keys(&events), [KeyCode::Down, KeyCode::Down]);
    }

    #[test]
    fn clicking_an_item_selects_it_then_presses_enter() {
        let mut builder = TreeBuilder::new("App");
        let update = builder.build(&list(2));
        let haiku = update.nodes[2].0;
        let events = default_events(&builder, &request(Action::Click, haiku), update.focus);
        assert_eq!(keys(&events), [KeyCode::Up, KeyCode::Up, KeyCode::Enter]);
        let events = default_events(
            &builder,
            &request(Action::Click, update.focus),
            update.focus,
        );
        assert_eq!(keys(&events), [KeyCode::Enter]);
    }

    #[test]
    fn unknown_targets_and_actions_produce_nothing() {
        let mut builder = TreeBuilder::new("App");
        let update = builder.build(&list(0));
        assert!(
            default_events(
                &builder,
                &request(Action::Click, NodeId(12345)),
                update.focus
            )
            .is_empty()
        );
        assert!(
            default_events(
                &builder,
                &request(Action::ScrollIntoView, update.focus),
                update.focus
            )
            .is_empty()
        );
    }

    #[test]
    fn frames_are_held_while_the_terminal_is_unfocused() {
        let bridge = AccessKitBridge::new("App");
        bridge.frame(&list(0));
        let first = bridge.state().published.clone().unwrap();
        bridge.terminal_focus(false);
        bridge.frame(&list(2));
        assert_eq!(bridge.state().published.as_ref(), Some(&first));
        bridge.terminal_focus(true);
        let published = bridge.state().published.clone().unwrap();
        assert_ne!(published.focus, first.focus);
        assert!(bridge.state().held.is_none());
    }

    #[test]
    fn a_host_hook_runs_before_the_default() {
        let bridge = AccessKitBridge::new("App").with_actions(|request, _| {
            (request.action == Action::Click)
                .then(|| vec![Event::Key(Key::new(KeyCode::Char('x')))])
        });
        bridge.frame(&list(0));
        let focus = bridge.state().published.as_ref().unwrap().focus;
        let hook = bridge.actions.as_ref().unwrap();
        let target = bridge.state().builder.published(focus).cloned();
        let events = hook(&request(Action::Click, focus), target.as_ref()).unwrap();
        assert_eq!(keys(&events), [KeyCode::Char('x')]);
    }
}
