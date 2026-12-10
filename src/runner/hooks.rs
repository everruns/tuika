//! What a runner does around each event and frame on behalf of optional
//! tooling: the devtools inspector and an accessibility bridge.
//!
//! The inspector methods are no-ops without `feature = "devtools"`, so both
//! loops call them unconditionally and carry no `cfg` of their own.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::access::{AccessBridge, AccessFrame, Document};

use crate::buffer::Buffer;
use crate::geometry::Rect;
use crate::{Event, Theme, UpdateResult};

#[derive(Clone, Debug, Default)]
pub(crate) struct FrameHooks {
    #[cfg(feature = "devtools")]
    pub(crate) inspector: Option<crate::devtools::Inspector>,
    pub(crate) access: Option<Bridge>,
}

/// The attached [`AccessBridge`], shared with the host that built it.
#[derive(Clone)]
pub(crate) struct Bridge(pub(crate) Arc<dyn AccessBridge>);

impl fmt::Debug for Bridge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AccessBridge")
    }
}

impl FrameHooks {
    /// Whether the run needs terminal focus reports for the bridge.
    pub(crate) fn wants_focus_reports(&self) -> bool {
        self.access.is_some()
    }

    /// Hand the bridge the loop's wake-up handle, once per run.
    pub(crate) fn attach(&self, redraw: &crate::live::RedrawHandle) {
        if let Some(bridge) = &self.access {
            bridge.0.attach(redraw.clone());
        }
    }

    /// A collector for the coming paint, when a bridge wants the document and
    /// screen-reader mode is not already collecting one.
    pub(crate) fn access_frame(&self, reader_active: bool) -> Option<AccessFrame> {
        (self.access.is_some() && !reader_active).then(AccessFrame::new)
    }

    /// Publish a painted frame's document.
    pub(crate) fn publish(&self, document: &Document) {
        if let Some(bridge) = &self.access {
            bridge.0.frame(document);
        }
    }

    /// Tell the bridge about a focus report; the application still gets it.
    pub(crate) fn observe(&self, event: &Event) {
        if let Some(bridge) = &self.access {
            match event {
                Event::FocusGained => bridge.0.terminal_focus(true),
                Event::FocusLost => bridge.0.terminal_focus(false),
                _ => {}
            }
        }
    }

    /// An input the bridge is holding for the application.
    pub(crate) fn poll_access(&self) -> Option<Event> {
        self.access
            .as_ref()
            .and_then(|bridge| bridge.0.poll_event())
    }

    /// Whether tooling claimed `event` before the application could see it.
    pub(crate) fn intercept(&self, event: &Event) -> bool {
        #[cfg(feature = "devtools")]
        if let Some(inspector) = &self.inspector {
            return inspector.handle(event);
        }
        let _ = event;
        false
    }

    /// Record a delivered event. Returns whether the frame must be repainted
    /// to show it, even if the application left it clean.
    pub(crate) fn delivered(&self, event: &Event, result: UpdateResult) -> bool {
        #[cfg(feature = "devtools")]
        if let Some(inspector) = &self.inspector {
            inspector.log_event(event, result);
            return inspector.mode().is_visible();
        }
        let _ = (event, result);
        false
    }

    /// Start a frame; the returned instant times the application's paint.
    pub(crate) fn begin_frame(&self) -> Instant {
        #[cfg(feature = "devtools")]
        if let Some(inspector) = &self.inspector {
            inspector.begin_frame();
        }
        Instant::now()
    }

    /// Paint tooling over the finished application frame.
    pub(crate) fn paint(&self, buffer: &mut Buffer, area: Rect, theme: &Theme) {
        #[cfg(feature = "devtools")]
        if let Some(inspector) = &self.inspector {
            inspector.paint(buffer, area, theme);
        }
        let _ = (buffer, area, theme);
    }

    /// Record a flushed frame.
    pub(crate) fn finish_frame(&self, paint: Duration, damage: usize) {
        #[cfg(feature = "devtools")]
        if let Some(inspector) = &self.inspector {
            inspector.record_frame(paint, damage);
        }
        let _ = (paint, damage);
    }
}
