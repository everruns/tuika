//! Clipboard reads through Kitty's clipboard protocol (OSC 5522).
//!
//! [`clipboard`](super::clipboard) writes text with OSC 52. Reading is a
//! different protocol: the app asks for one or more MIME types and the terminal
//! answers — after asking the user, as it should — with the data in base64
//! chunks. Images come through the same way as text, which is what lets a host
//! accept a pasted screenshot without shelling out to a platform tool.
//!
//! The exchange, all of it on the tty:
//!
//! ```text
//! app → OSC 5522 ; type=read ; base64("text/plain image/png") ST
//! terminal → OSC 5522 ; type=read:status=OK ST
//! terminal → OSC 5522 ; type=read:status=DATA:mime=base64(type) ; base64(chunk) ST   (repeated)
//! terminal → OSC 5522 ; type=read:status=DONE ST
//! ```
//!
//! An error status (`EPERM`, `ENOSYS`, `EBUSY`) replaces `OK` and ends the
//! exchange.
//!
//! Like everything in [`term`](super), the pieces are pure and testable:
//! [`ReadRequest::encode`] builds the request, and [`ReadDecoder`] turns reply
//! bytes into [`ClipboardData`]. [`read`] runs the round-trip on a Unix tty, the
//! way [`Capabilities::query`](super::capabilities::Capabilities::query) does,
//! so it has the same rule: **nothing else may be reading stdin while it runs.**
//! The answer arrives among the user's keystrokes, and an input reader that does
//! not know OSC 5522 would turn it into stray key presses.
//!
//! Support is detected with a mode query: send [`SUPPORT_QUERY`] and parse the
//! answer with [`parse_support_reply`].

use super::clipboard::base64_encode;

/// DECRQM for mode 5522: does the terminal speak the clipboard protocol?
pub const SUPPORT_QUERY: &str = "\x1b[?5522$p";

/// Largest decoded clipboard [`ReadDecoder`] accepts by default: 64 MiB, room
/// for a large screenshot while still bounding what a reply can make the host
/// allocate.
pub const DEFAULT_LIMIT: usize = 64 * 1024 * 1024;

/// Longest single OSC frame the decoder buffers. The protocol caps a chunk at
/// 4096 bytes before encoding, so a well-formed frame is under 6 KiB; anything
/// longer is malformed and dropped rather than buffered without bound.
const MAX_FRAME: usize = 16 * 1024;

const ST: &str = "\x1b\\";

/// Read the answer to [`SUPPORT_QUERY`] out of `reply`: `Some(true)` when the
/// terminal reports the mode as recognised, `Some(false)` when it reports it
/// unknown (`0`) or permanently unset (`4`), `None` when no answer is in
/// `reply`.
pub fn parse_support_reply(reply: &[u8]) -> Option<bool> {
    let needle = b"\x1b[?5522;";
    let start = reply.windows(needle.len()).position(|w| w == needle)? + needle.len();
    let rest = &reply[start..];
    let end = rest.windows(2).position(|w| w == b"$y")?;
    let value: u8 = std::str::from_utf8(&rest[..end]).ok()?.parse().ok()?;
    Some(!matches!(value, 0 | 4))
}

/// Which selection a [`ReadRequest`] reads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Location {
    /// The system clipboard.
    #[default]
    Clipboard,
    /// The primary selection (X11 / Wayland middle-click). Terminals on
    /// systems without one answer [`ReadError::Unavailable`].
    Primary,
}

/// A clipboard read request.
///
/// ```
/// use tuika::term::clipboard_read::ReadRequest;
///
/// let request = ReadRequest::mime_types(["text/plain", "image/png"]);
/// let bytes = request.encode().expect("valid request");
/// assert!(bytes.starts_with("\x1b]5522;type=read;"));
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadRequest {
    /// MIME types asked for, or `None` to list what the clipboard offers.
    mime_types: Option<Vec<String>>,
    location: Location,
    id: Option<String>,
    password: Option<(String, String)>,
}

impl ReadRequest {
    /// Ask for the data under each of `types`, in order of preference.
    pub fn mime_types<I, S>(types: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            mime_types: Some(types.into_iter().map(Into::into).collect()),
            location: Location::default(),
            id: None,
            password: None,
        }
    }

    /// Ask which MIME types the clipboard holds, without reading any data.
    /// Terminals answer this without prompting the user.
    pub fn list_types() -> Self {
        Self {
            mime_types: None,
            location: Location::default(),
            id: None,
            password: None,
        }
    }

    /// Read `location` instead of the clipboard.
    pub fn location(mut self, location: Location) -> Self {
        self.location = location;
        self
    }

    /// Tag the request with an id the terminal echoes in every reply, so a
    /// multiplexer can route answers. Characters outside `[A-Za-z0-9-_+.]` are
    /// dropped, as the terminal would drop them.
    pub fn id(mut self, id: &str) -> Self {
        let id: String = id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+' | '.'))
            .collect();
        self.id = (!id.is_empty()).then_some(id);
        self
    }

    /// The sanitized id, if one was set.
    pub(crate) fn id_value(&self) -> Option<&str> {
        self.id.as_deref()
    }

    /// Identify the app with a `name` and `password` the user can approve
    /// once, instead of on every read. Use a random password (a UUID, say) per
    /// install. The terminal shows `name` in its permission prompt.
    pub fn password(mut self, name: &str, password: &str) -> Self {
        self.password = Some((name.to_string(), password.to_string()));
        self
    }

    /// The request as an escape sequence, or `None` when a MIME type is empty
    /// or contains whitespace or a control character — it could not be sent as
    /// one item of the space-separated list.
    pub fn encode(&self) -> Option<String> {
        let payload = match &self.mime_types {
            None => ".".to_string(),
            Some(types) => {
                if types.is_empty()
                    || types.iter().any(|t| {
                        t.is_empty() || t.chars().any(|c| c.is_whitespace() || c.is_control())
                    })
                {
                    return None;
                }
                types.join(" ")
            }
        };
        let mut metadata = String::from("type=read");
        if self.location == Location::Primary {
            metadata.push_str(":loc=primary");
        }
        if let Some(id) = &self.id {
            metadata.push_str(":id=");
            metadata.push_str(id);
        }
        if let Some((name, password)) = &self.password {
            metadata.push_str(":name=");
            metadata.push_str(&base64_encode(name.as_bytes()));
            metadata.push_str(":pw=");
            metadata.push_str(&base64_encode(password.as_bytes()));
        }
        Some(format!(
            "\x1b]5522;{metadata};{}{ST}",
            base64_encode(payload.as_bytes())
        ))
    }
}

/// Why a read produced no data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadError {
    /// `EPERM`: the user or the system refused.
    Denied,
    /// `ENOSYS`: the requested location or type is not available.
    Unavailable,
    /// `EBUSY`: someone else is using the clipboard (another multiplexer
    /// window, typically). Retrying later may work.
    Busy,
    /// Another status the protocol may add later, verbatim.
    Other(String),
    /// The reply would decode to more than the decoder's limit.
    TooLarge,
    /// No complete answer arrived in time ([`read`] only).
    Timeout,
}

impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Denied => f.write_str("clipboard read denied"),
            Self::Unavailable => f.write_str("clipboard location or type unavailable"),
            Self::Busy => f.write_str("clipboard busy"),
            Self::Other(status) => write!(f, "clipboard read failed: {status}"),
            Self::TooLarge => f.write_str("clipboard data exceeds the size limit"),
            Self::Timeout => f.write_str("no clipboard answer in time"),
        }
    }
}

impl std::error::Error for ReadError {}

/// What a successful read returned: data per MIME type, in the order the
/// terminal sent it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClipboardData {
    /// `(mime type, bytes)` pairs.
    pub items: Vec<(String, Vec<u8>)>,
}

impl ClipboardData {
    /// The bytes for `mime`, if the terminal sent it.
    pub fn get(&self, mime: &str) -> Option<&[u8]> {
        self.items
            .iter()
            .find(|(m, _)| m == mime)
            .map(|(_, data)| data.as_slice())
    }

    /// The first `text/plain` item (any charset parameter) as UTF-8, lossily.
    pub fn text(&self) -> Option<String> {
        self.items
            .iter()
            .find(|(m, _)| m == "text/plain" || m.starts_with("text/plain;"))
            .map(|(_, data)| String::from_utf8_lossy(data).into_owned())
    }

    /// The MIME types offered, for the answer to [`ReadRequest::list_types`]:
    /// the list the terminal sent as data, or the item types themselves.
    pub fn mime_types(&self) -> Vec<String> {
        if let Some(list) = self.get(".") {
            return String::from_utf8_lossy(list)
                .split_whitespace()
                .map(str::to_string)
                .collect();
        }
        self.items.iter().map(|(m, _)| m.clone()).collect()
    }
}

/// Incremental decoder for OSC 5522 read replies.
///
/// Feed it bytes as they arrive; it returns the finished result once a
/// `DONE` or error status is seen. Bytes that are not part of an OSC 5522 frame
/// are kept in [`passthrough`](Self::take_passthrough), so a host that owns its
/// input reader can hand them on as ordinary input.
#[derive(Debug)]
pub struct ReadDecoder {
    limit: usize,
    /// Bytes of an escape sequence that may still turn out to be an OSC 5522
    /// frame.
    frame: Vec<u8>,
    in_frame: bool,
    passthrough: Vec<u8>,
    items: Vec<(String, Vec<u8>)>,
    decoded: usize,
    id: Option<String>,
    failed: Option<ReadError>,
}

impl Default for ReadDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl ReadDecoder {
    /// A decoder with the [`DEFAULT_LIMIT`].
    pub fn new() -> Self {
        Self::with_limit(DEFAULT_LIMIT)
    }

    /// A decoder that fails with [`ReadError::TooLarge`] past `limit` decoded
    /// bytes.
    pub fn with_limit(limit: usize) -> Self {
        Self {
            limit,
            frame: Vec::new(),
            in_frame: false,
            passthrough: Vec::new(),
            items: Vec::new(),
            decoded: 0,
            id: None,
            failed: None,
        }
    }

    /// Only accept replies carrying this request id (see
    /// [`ReadRequest::id`]); others pass through.
    pub fn expect_id(mut self, id: &str) -> Self {
        self.id = Some(id.to_string());
        self
    }

    /// Bytes seen that were not part of a clipboard reply, drained.
    pub fn take_passthrough(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.passthrough)
    }

    /// Consume `bytes`. Returns the result once the reply is complete; later
    /// bytes are passed through untouched.
    pub fn feed(&mut self, bytes: &[u8]) -> Option<Result<ClipboardData, ReadError>> {
        for (i, &b) in bytes.iter().enumerate() {
            if let Some(result) = self.push(b) {
                self.passthrough.extend_from_slice(&bytes[i + 1..]);
                return Some(result);
            }
        }
        None
    }

    fn push(&mut self, b: u8) -> Option<Result<ClipboardData, ReadError>> {
        if !self.in_frame {
            if b == 0x1b {
                self.in_frame = true;
                self.frame.clear();
                self.frame.push(b);
            } else {
                self.passthrough.push(b);
            }
            return None;
        }
        self.frame.push(b);
        const PREFIX: &[u8] = b"\x1b]5522;";
        let len = self.frame.len();
        if len <= PREFIX.len() {
            if self.frame[..] != PREFIX[..len] {
                // Some other escape sequence: hand it on.
                self.in_frame = false;
                self.passthrough.append(&mut self.frame);
            }
            return None;
        }
        let terminated = if b == 0x07 {
            Some(len - 1)
        } else if b == b'\\' && self.frame[len - 2] == 0x1b {
            Some(len - 2)
        } else {
            None
        };
        let Some(end) = terminated else {
            if len > MAX_FRAME {
                // Unterminated or oversized: drop it rather than grow.
                self.in_frame = false;
                self.frame.clear();
            }
            return None;
        };
        self.in_frame = false;
        let body = self.frame[PREFIX.len()..end].to_vec();
        self.frame.clear();
        self.frame_done(&body)
    }

    fn frame_done(&mut self, body: &[u8]) -> Option<Result<ClipboardData, ReadError>> {
        let Ok(body) = std::str::from_utf8(body) else {
            return None;
        };
        let (metadata, payload) = body.split_once(';').unwrap_or((body, ""));
        let mut kind = None;
        let mut status = None;
        let mut mime = None;
        let mut id = None;
        for pair in metadata.split(':') {
            match pair.split_once('=') {
                Some(("type", v)) => kind = Some(v),
                Some(("status", v)) => status = Some(v),
                Some(("mime", v)) => mime = Some(v),
                Some(("id", v)) => id = Some(v),
                _ => {}
            }
        }
        if kind != Some("read") || (self.id.is_some() && id != self.id.as_deref()) {
            // Not ours (a write reply, a paste event, another request).
            return None;
        }
        match status? {
            "OK" => None,
            "DATA" => {
                if self.failed.is_some() {
                    return None;
                }
                let mime = mime
                    .and_then(base64_decode)
                    .map(|m| String::from_utf8_lossy(&m).into_owned())?;
                let data = base64_decode(payload)?;
                self.decoded = self.decoded.saturating_add(data.len());
                if self.decoded > self.limit {
                    self.items.clear();
                    self.failed = Some(ReadError::TooLarge);
                    return None;
                }
                match self.items.last_mut() {
                    Some((last, bytes)) if *last == mime => bytes.extend_from_slice(&data),
                    _ => self.items.push((mime, data)),
                }
                None
            }
            "DONE" => Some(match self.failed.take() {
                Some(error) => Err(error),
                None => Ok(ClipboardData {
                    items: std::mem::take(&mut self.items),
                }),
            }),
            "EPERM" => Some(Err(ReadError::Denied)),
            "ENOSYS" => Some(Err(ReadError::Unavailable)),
            "EBUSY" => Some(Err(ReadError::Busy)),
            other => Some(Err(ReadError::Other(other.to_string()))),
        }
    }
}

/// Strict standard base64 (RFC 4648 §4) with required padding; `None` on any
/// other byte, whitespace included, as the protocol asks.
fn base64_decode(text: &str) -> Option<Vec<u8>> {
    fn value(c: u8) -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    }
    let bytes = text.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    let chunks = bytes.len() / 4;
    for (i, chunk) in bytes.chunks_exact(4).enumerate() {
        let last = i + 1 == chunks;
        let pad = chunk.iter().rev().take_while(|&&c| c == b'=').count();
        if pad > 2 || (pad > 0 && !last) {
            return None;
        }
        let mut n = 0u32;
        for &c in &chunk[..4 - pad] {
            n = (n << 6) | value(c)?;
        }
        n <<= 6 * pad as u32;
        let triple = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
        out.extend_from_slice(&triple[..3 - pad]);
    }
    Some(out)
}

/// Read the clipboard: send `request`, then decode the answer from stdin for up
/// to `timeout`.
///
/// **Only while nothing else reads stdin** — before a [`Runner`](crate::Runner)
/// starts, or after it returns — and in raw mode. Bytes that arrive and are not
/// part of the reply (keys the user typed meanwhile) are returned beside the
/// result so the host can replay them. On non-ttys and non-Unix platforms this
/// returns `Err(ReadError::Unavailable)` without writing anything.
pub fn read(
    request: &ReadRequest,
    timeout: std::time::Duration,
) -> (Result<ClipboardData, ReadError>, Vec<u8>) {
    let Some(encoded) = request.encode() else {
        return (Err(ReadError::Other("invalid request".into())), Vec::new());
    };
    let mut decoder = ReadDecoder::new();
    if let Some(id) = &request.id {
        decoder = decoder.expect_id(id);
    }
    read_tty(&encoded, decoder, timeout)
}

#[cfg(unix)]
fn read_tty(
    encoded: &str,
    mut decoder: ReadDecoder,
    timeout: std::time::Duration,
) -> (Result<ClipboardData, ReadError>, Vec<u8>) {
    use std::fs::File;
    use std::io::{IsTerminal, Read, Write, stdin, stdout};
    use std::mem::ManuallyDrop;
    use std::os::fd::FromRawFd;
    use std::sync::mpsc;
    use std::thread;

    if !stdin().is_terminal() || !stdout().is_terminal() {
        return (Err(ReadError::Unavailable), Vec::new());
    }
    {
        let mut out = stdout();
        if out
            .write_all(encoded.as_bytes())
            .and_then(|()| out.flush())
            .is_err()
        {
            return (Err(ReadError::Unavailable), Vec::new());
        }
    }
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        // Borrow fd 0 without owning it, as the capability probe does.
        let mut input = ManuallyDrop::new(unsafe { File::from_raw_fd(0) });
        let mut buf = [0u8; 4096];
        loop {
            match input.read(&mut buf) {
                Ok(0) | Err(_) => {
                    let _ = tx.send((Err(ReadError::Unavailable), decoder.take_passthrough()));
                    return;
                }
                Ok(n) => {
                    if let Some(result) = decoder.feed(&buf[..n]) {
                        let _ = tx.send((result, decoder.take_passthrough()));
                        return;
                    }
                }
            }
        }
    });
    rx.recv_timeout(timeout)
        .unwrap_or((Err(ReadError::Timeout), Vec::new()))
}

#[cfg(not(unix))]
fn read_tty(
    _encoded: &str,
    _decoder: ReadDecoder,
    _timeout: std::time::Duration,
) -> (Result<ClipboardData, ReadError>, Vec<u8>) {
    (Err(ReadError::Unavailable), Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(metadata: &str, payload: &str) -> Vec<u8> {
        format!("\x1b]5522;{metadata};{payload}\x1b\\").into_bytes()
    }

    fn b64(s: &[u8]) -> String {
        base64_encode(s)
    }

    #[test]
    fn requests_encode_types_location_id_and_password() {
        let request = ReadRequest::mime_types(["text/plain", "image/png"]);
        assert_eq!(
            request.encode().unwrap(),
            format!("\x1b]5522;type=read;{}\x1b\\", b64(b"text/plain image/png"))
        );
        // Any value works; a runtime one keeps scanners from reading a
        // fixture as a hard-coded credential.
        let password = format!("pw{}", std::process::id());
        let request = ReadRequest::list_types()
            .location(Location::Primary)
            .id("tab 1/α")
            .password("tuika", &password);
        assert_eq!(
            request.encode().unwrap(),
            format!(
                "\x1b]5522;type=read:loc=primary:id=tab1:name={}:pw={};{}\x1b\\",
                b64(b"tuika"),
                b64(password.as_bytes()),
                b64(b".")
            )
        );
        for bad in ["", "text/plain image/png", "text/\u{1b}"] {
            assert_eq!(ReadRequest::mime_types([bad]).encode(), None, "{bad:?}");
        }
        assert_eq!(ReadRequest::mime_types(Vec::<String>::new()).encode(), None);
    }

    #[test]
    fn a_reply_decodes_chunks_per_type_and_passes_other_bytes_through() {
        let mut stream = b"ab".to_vec();
        stream.extend(frame("type=read:status=OK", ""));
        stream.extend(frame(
            &format!("type=read:status=DATA:mime={}", b64(b"text/plain")),
            &b64(b"hello "),
        ));
        stream.extend(b"\x1b[A");
        stream.extend(frame(
            &format!("type=read:status=DATA:mime={}", b64(b"text/plain")),
            &b64(b"world"),
        ));
        stream.extend(frame(
            &format!("type=read:status=DATA:mime={}", b64(b"image/png")),
            &b64(&[0x89, b'P', b'N', b'G']),
        ));
        stream.extend(frame("type=read:status=DONE", ""));
        stream.extend(b"z");

        // Byte by byte, to cover frames split across reads.
        let mut decoder = ReadDecoder::new();
        let mut result = None;
        for b in &stream {
            if let Some(r) = decoder.feed(std::slice::from_ref(b)) {
                result = Some(r);
            }
        }
        let data = result.expect("complete").expect("ok");
        assert_eq!(data.text().as_deref(), Some("hello world"));
        assert_eq!(data.get("image/png"), Some(&[0x89, b'P', b'N', b'G'][..]));
        assert_eq!(data.mime_types(), ["text/plain", "image/png"]);
        assert_eq!(decoder.take_passthrough(), b"ab\x1b[Az");

        // In one buffer, trailing bytes pass through too.
        let mut decoder = ReadDecoder::new();
        assert!(decoder.feed(&stream).unwrap().is_ok());
        assert_eq!(decoder.take_passthrough(), b"ab\x1b[Az");
    }

    #[test]
    fn error_statuses_end_the_read() {
        for (status, error) in [
            ("EPERM", ReadError::Denied),
            ("ENOSYS", ReadError::Unavailable),
            ("EBUSY", ReadError::Busy),
            ("EWHAT", ReadError::Other("EWHAT".into())),
        ] {
            let mut decoder = ReadDecoder::new();
            assert_eq!(
                decoder.feed(&frame(&format!("type=read:status={status}"), "")),
                Some(Err(error))
            );
        }
    }

    #[test]
    fn the_size_limit_fails_the_read_without_keeping_data() {
        let mut decoder = ReadDecoder::with_limit(4);
        let data = format!("type=read:status=DATA:mime={}", b64(b"text/plain"));
        assert_eq!(decoder.feed(&frame(&data, &b64(b"abc"))), None);
        assert_eq!(decoder.feed(&frame(&data, &b64(b"de"))), None);
        assert!(decoder.items.is_empty());
        assert_eq!(
            decoder.feed(&frame("type=read:status=DONE", "")),
            Some(Err(ReadError::TooLarge))
        );
    }

    #[test]
    fn ids_filter_replies_and_other_frames_are_ignored() {
        let mut decoder = ReadDecoder::new().expect_id("mine");
        assert_eq!(
            decoder.feed(&frame("type=read:status=DONE:id=other", "")),
            None
        );
        assert_eq!(
            decoder.feed(&frame("type=write:status=DONE:id=mine", "")),
            None
        );
        assert_eq!(
            decoder.feed(&frame("type=read:status=DONE:id=mine", "")),
            Some(Ok(ClipboardData::default()))
        );
        // BEL also terminates.
        let mut decoder = ReadDecoder::new();
        assert!(
            decoder
                .feed(b"\x1b]5522;type=read:status=DONE;\x07")
                .is_some()
        );
    }

    #[test]
    fn malformed_and_oversized_frames_are_dropped() {
        let mut decoder = ReadDecoder::new();
        let bad = format!("type=read:status=DATA:mime={}", b64(b"text/plain"));
        assert_eq!(decoder.feed(&frame(&bad, "not base64!")), None);
        assert_eq!(decoder.feed(&frame(&bad, "Zm9v\nYmFy")), None);
        let mut huge = b"\x1b]5522;type=read:status=DATA;".to_vec();
        huge.resize(MAX_FRAME + 10, b'A');
        assert_eq!(decoder.feed(&huge), None);
        assert!(decoder.frame.is_empty());
        let done = decoder
            .feed(&frame("type=read:status=DONE", ""))
            .unwrap()
            .unwrap();
        assert!(done.items.is_empty());
    }

    #[test]
    fn listing_types_reads_the_list() {
        let mut decoder = ReadDecoder::new();
        decoder.feed(&frame(
            &format!("type=read:status=DATA:mime={}", b64(b".")),
            &b64(b"text/plain image/png"),
        ));
        let data = decoder
            .feed(&frame("type=read:status=DONE", ""))
            .unwrap()
            .unwrap();
        assert_eq!(data.mime_types(), ["text/plain", "image/png"]);
    }

    #[test]
    fn support_reply_parses_mode_values() {
        assert_eq!(parse_support_reply(b"x\x1b[?5522;1$y"), Some(true));
        assert_eq!(parse_support_reply(b"\x1b[?5522;2$y"), Some(true));
        assert_eq!(parse_support_reply(b"\x1b[?5522;0$y"), Some(false));
        assert_eq!(parse_support_reply(b"\x1b[?5522;4$y"), Some(false));
        assert_eq!(parse_support_reply(b"\x1b[?2026;1$y"), None);
        assert_eq!(parse_support_reply(b"\x1b[?5522;x$y"), None);
    }

    #[test]
    fn base64_round_trips_and_rejects_bad_input() {
        for data in [&b""[..], b"f", b"fo", b"foo", b"foob", &[0, 255, 128, 7, 9]] {
            assert_eq!(base64_decode(&base64_encode(data)).as_deref(), Some(data));
        }
        for bad in ["Zg", "Z===", "Zg==Zg==", "Zm9v YmFy", "Zm9v\n", "@@@@"] {
            assert_eq!(base64_decode(bad), None, "{bad:?}");
        }
    }
}
