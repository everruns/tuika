//! Clipboard reads inside a running app.
//!
//! An application asks through a [`ClipboardHandle`]. The runner's loop sends
//! the request between frames, so the escape never lands in the middle of one,
//! and the reply comes back through tuika's own input reader as an
//! [`Event::Clipboard`]. Without that reader nothing could tell the reply from
//! typed keys, so a runner reading input through crossterm answers every
//! request with [`ReadError::Unavailable`] straight away.

use std::collections::VecDeque;
use std::io::Write;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::event::Event;
use crate::term::clipboard_read::{
    ClipboardData, ReadDecoder, ReadError, ReadRequest, SUPPORT_QUERY, parse_support_reply,
};

/// How long the terminal has to show it heard the request at all. The support
/// query is answered at once by any terminal that knows DECRQM, so silence past
/// this means nobody is listening.
const FIRST_ANSWER: Duration = Duration::from_secs(5);

/// How long a read may take once the terminal has answered. It may be waiting
/// on the user to allow the read, so this is generous.
const WHOLE_READ: Duration = Duration::from_secs(120);

/// Ask the running app's terminal for clipboard contents.
///
/// Get one from [`Runner::clipboard_handle`](super::Runner::clipboard_handle).
/// Clones share the runner. Each [`read`](Self::read) is answered by exactly
/// one [`Event::Clipboard`] delivered to `update`: the data, or why there is
/// none. One read is in flight at a time; a second one sent meanwhile is
/// answered with [`ReadError::Busy`].
///
/// Reads need tuika's own input reader, which the runner uses on a Unix
/// terminal in [`ScreenMode::Alternate`](crate::screen::ScreenMode::Alternate)
/// once a handle has been taken; anywhere else the answer is
/// [`ReadError::Unavailable`].
#[derive(Clone, Default)]
pub struct ClipboardHandle {
    broker: Arc<Mutex<Broker>>,
}

impl std::fmt::Debug for ClipboardHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClipboardHandle").finish_non_exhaustive()
    }
}

#[derive(Default)]
struct Broker {
    queued: VecDeque<ReadRequest>,
    /// The app took a handle, so the runner should read input itself.
    wanted: bool,
    live: bool,
    in_flight: Option<InFlight>,
    ready: VecDeque<Result<ClipboardData, ReadError>>,
    next_id: u64,
}

struct InFlight {
    decoder: ReadDecoder,
    deadline: Instant,
    answered: bool,
}

impl ClipboardHandle {
    /// Ask for the clipboard. The answer arrives later as
    /// [`Event::Clipboard`].
    pub fn read(&self, request: ReadRequest) {
        self.lock().queued.push_back(request);
    }

    fn lock(&self) -> MutexGuard<'_, Broker> {
        self.broker
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    pub(crate) fn mark_wanted(&self) {
        self.lock().wanted = true;
    }

    pub(crate) fn is_wanted(&self) -> bool {
        self.lock().wanted
    }

    /// Mark whether replies can reach the broker: true while tuika's input
    /// reader runs. Going offline fails whatever was in flight.
    pub(crate) fn set_live(&self, live: bool) {
        let mut broker = self.lock();
        broker.live = live;
        if !live && broker.in_flight.take().is_some() {
            broker.ready.push_back(Err(ReadError::Unavailable));
        }
    }

    /// Send queued requests, expire a stalled one, and hand back the next
    /// answer to deliver. `out` is the terminal; it is written only while live.
    pub(crate) fn pump(&self, out: &mut dyn Write, now: Instant) -> Option<Event> {
        let mut broker = self.lock();
        while let Some(mut request) = broker.queued.pop_front() {
            if !broker.live {
                broker.ready.push_back(Err(ReadError::Unavailable));
                continue;
            }
            if broker.in_flight.is_some() {
                broker.ready.push_back(Err(ReadError::Busy));
                continue;
            }
            // Tag the request so a reply meant for another program sharing the
            // terminal is not mistaken for ours.
            let id = request.id_value().map(str::to_owned).unwrap_or_else(|| {
                broker.next_id += 1;
                format!("tuika{}", broker.next_id)
            });
            request = request.id(&id);
            let Some(encoded) = request.encode() else {
                broker
                    .ready
                    .push_back(Err(ReadError::Other("invalid request".into())));
                continue;
            };
            let sent = out
                .write_all(SUPPORT_QUERY.as_bytes())
                .and_then(|()| out.write_all(encoded.as_bytes()))
                .and_then(|()| out.flush());
            if sent.is_err() {
                broker.ready.push_back(Err(ReadError::Unavailable));
                continue;
            }
            broker.in_flight = Some(InFlight {
                decoder: ReadDecoder::new().expect_id(&id),
                deadline: now + FIRST_ANSWER,
                answered: false,
            });
        }
        if broker
            .in_flight
            .as_ref()
            .is_some_and(|flight| now >= flight.deadline)
        {
            broker.in_flight = None;
            broker.ready.push_back(Err(ReadError::Timeout));
        }
        broker.ready.pop_front().map(Event::Clipboard)
    }

    /// Offer a reply frame from the input reader. Returns the finished answer
    /// when this frame completes the read in flight.
    pub(crate) fn reply(&self, frame: &[u8], now: Instant) -> Option<Event> {
        let mut broker = self.lock();
        let flight = broker.in_flight.as_mut()?;
        let result = match parse_support_reply(frame) {
            Some(false) => Some(Err(ReadError::Unavailable)),
            Some(true) => None,
            None => flight.decoder.feed(frame),
        };
        if !flight.answered
            && (result.is_some()
                || frame.starts_with(b"\x1b[?5522;")
                || frame.starts_with(b"\x1b]5522;"))
        {
            flight.answered = true;
            flight.deadline = now + WHOLE_READ;
        }
        let result = result?;
        broker.in_flight = None;
        Some(Event::Clipboard(result))
    }

    /// When the read in flight times out, so a waiting loop can wake for it.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.lock().in_flight.as_ref().map(|flight| flight.deadline)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::term::clipboard::base64_encode;

    fn frame(meta: &str, payload: &str) -> Vec<u8> {
        format!("\x1b]5522;{meta};{payload}\x1b\\").into_bytes()
    }

    #[test]
    fn offline_reads_are_answered_unavailable_without_writing() {
        let handle = ClipboardHandle::default();
        handle.read(ReadRequest::mime_types(["text/plain"]));
        let mut out = Vec::new();
        assert_eq!(
            handle.pump(&mut out, Instant::now()),
            Some(Event::Clipboard(Err(ReadError::Unavailable)))
        );
        assert!(out.is_empty());
        assert_eq!(handle.pump(&mut out, Instant::now()), None);
    }

    #[test]
    fn a_live_read_round_trips_and_a_second_is_busy() {
        let handle = ClipboardHandle::default();
        handle.set_live(true);
        handle.read(ReadRequest::mime_types(["text/plain"]));
        handle.read(ReadRequest::mime_types(["text/plain"]));
        let now = Instant::now();
        let mut out = Vec::new();
        assert_eq!(
            handle.pump(&mut out, now),
            Some(Event::Clipboard(Err(ReadError::Busy)))
        );
        let sent = String::from_utf8(out).unwrap();
        assert!(sent.starts_with(SUPPORT_QUERY));
        assert!(sent.contains("id=tuika1"), "{sent:?}");

        assert_eq!(handle.reply(b"\x1b[?5522;1$y", now), None);
        let meta = "type=read:status=OK:id=tuika1";
        assert_eq!(handle.reply(&frame(meta, ""), now), None);
        let data = format!(
            "type=read:status=DATA:id=tuika1:mime={}",
            base64_encode(b"text/plain")
        );
        assert_eq!(
            handle.reply(&frame(&data, &base64_encode(b"hi")), now),
            None
        );
        let Some(Event::Clipboard(Ok(data))) =
            handle.reply(&frame("type=read:status=DONE:id=tuika1", ""), now)
        else {
            panic!("a finished read");
        };
        assert_eq!(data.text().as_deref(), Some("hi"));
        assert_eq!(handle.deadline(), None);
    }

    #[test]
    fn unsupported_and_silent_terminals_fail_fast() {
        let handle = ClipboardHandle::default();
        handle.set_live(true);
        let now = Instant::now();
        handle.read(ReadRequest::mime_types(["text/plain"]));
        let _ = handle.pump(&mut Vec::new(), now);
        assert_eq!(
            handle.reply(b"\x1b[?5522;0$y", now),
            Some(Event::Clipboard(Err(ReadError::Unavailable)))
        );

        handle.read(ReadRequest::mime_types(["text/plain"]));
        let _ = handle.pump(&mut Vec::new(), now);
        assert_eq!(handle.pump(&mut Vec::new(), now + FIRST_ANSWER / 2), None);
        assert_eq!(
            handle.pump(&mut Vec::new(), now + FIRST_ANSWER),
            Some(Event::Clipboard(Err(ReadError::Timeout)))
        );
    }

    #[test]
    fn an_answer_extends_the_deadline_for_a_permission_prompt() {
        let handle = ClipboardHandle::default();
        handle.set_live(true);
        let now = Instant::now();
        handle.read(ReadRequest::mime_types(["text/plain"]));
        let _ = handle.pump(&mut Vec::new(), now);
        assert_eq!(handle.reply(b"\x1b[?5522;1$y", now), None);
        assert_eq!(handle.pump(&mut Vec::new(), now + FIRST_ANSWER * 2), None);
        assert_eq!(handle.deadline(), Some(now + WHOLE_READ));
    }

    #[test]
    fn going_offline_fails_the_read_in_flight() {
        let handle = ClipboardHandle::default();
        handle.set_live(true);
        handle.read(ReadRequest::list_types());
        let _ = handle.pump(&mut Vec::new(), Instant::now());
        handle.set_live(false);
        assert_eq!(
            handle.pump(&mut Vec::new(), Instant::now()),
            Some(Event::Clipboard(Err(ReadError::Unavailable)))
        );
    }
}
