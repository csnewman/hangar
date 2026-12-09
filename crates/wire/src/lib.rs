//! Hangar's wire: what the apps and the server say over a WebSocket that
//! may drop, as one does on a train. Every message is numbered by its place
//! in its direction and kept by its sender until the other side says it has
//! it, so when a socket drops another takes up where it left off, each side
//! sending only what the other has not had; and every message travels
//! compressed, one deflate stream a direction for as long as the socket
//! lasts.
//!
//! A client asks for it with the [`HEADER`] header, `1`, when it opens a
//! socket; a server that speaks it answers with the same header, `1` and the
//! session's token. Taking a session up again, the client opens a socket to
//! the server's resume path for that token, saying in the header `1` and how
//! many of the server's messages it has; the server answers `1` and how many
//! of the client's it has. Each then sends the other's next message onward.
//! A server that does not answer with the header speaks plain WebSocket
//! messages, as before there was a wire.
//!
//! On the socket every message is binary: a tag byte, then
//!
//! - `b`, `t`: a binary or text message, as it is;
//! - `B`, `T`: the same, deflated: the stream's next piece, flushed so the
//!   message is whole, without the flush's last four bytes (00 00 ff ff), as
//!   permessage-deflate (RFC 7692) has it;
//! - `c`: the end, from the side that sends it: a two-byte code, then the
//!   reason;
//! - `a`: how many of the other side's messages have arrived, eight bytes,
//!   big-endian.
//!
//! Every tag but `a` is a message and counts.

use std::collections::VecDeque;
use std::fmt;
use std::time::{Duration, Instant};

use flate2::{Compress, Compression, Decompress, FlushCompress, FlushDecompress, Status};

/// The header that asks for the wire and answers it.
pub const HEADER: &str = "hangar-wire";

/// The version of the wire this crate speaks.
pub const VERSION: u32 = 1;

/// How much may arrive before it is acknowledged, and how long it may wait.
pub const ACK_BYTES: usize = 64 << 10;
pub const ACK_AFTER: Duration = Duration::from_secs(1);

/// Messages shorter than this go as they are: a key's few bytes come out
/// of deflate no smaller.
pub const DEFLATE_FROM: usize = 32;

const TAIL: [u8; 4] = [0, 0, 0xff, 0xff];

/// A message, as either side's own code sends and takes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    Binary(Vec<u8>),
    Text(String),
    /// The end: a WebSocket close code and why.
    Close(u16, String),
}

impl Message {
    /// Its size, for what is kept and what is acknowledged.
    pub fn len(&self) -> usize {
        match self {
            Message::Binary(b) => b.len(),
            Message::Text(t) => t.len(),
            Message::Close(_, why) => 2 + why.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// What a socket's message was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    Message(Message),
    /// The other side has this many of this side's messages.
    Ack(u64),
}

/// A message that cannot be read: the socket is to be dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

/// What the client's header says opening a socket: the wire's version.
pub fn offer() -> String {
    VERSION.to_string()
}

/// The header's value with an argument: the server's token, or a count of
/// messages taking a session up again.
pub fn with(arg: impl fmt::Display) -> String {
    format!("{VERSION} {arg}")
}

/// Reads a header's value: its version, if this crate speaks it, and its
/// argument (empty if none).
pub fn parse(value: &str) -> Option<&str> {
    let mut parts = value.trim().splitn(2, ' ');
    let version: u32 = parts.next()?.parse().ok()?;
    (version == VERSION).then(|| parts.next().unwrap_or("").trim())
}

/// One direction's messages as their sender keeps them: each numbered, 1
/// first, and kept until the other side says it has it.
#[derive(Debug, Default)]
pub struct Outbox {
    sent: u64,
    kept: VecDeque<Message>,
    bytes: usize,
}

impl Outbox {
    /// Numbers a message and keeps it, giving its number.
    pub fn push(&mut self, m: Message) -> u64 {
        self.bytes += m.len();
        self.kept.push_back(m);
        self.sent += 1;
        self.sent
    }

    /// How many messages have been numbered.
    pub fn sent(&self) -> u64 {
        self.sent
    }

    /// How many the other side has said it has.
    pub fn acked(&self) -> u64 {
        self.sent - self.kept.len() as u64
    }

    /// The size of what is kept.
    pub fn kept_bytes(&self) -> usize {
        self.bytes
    }

    /// Takes the other side's word that it has n messages, letting them
    /// go. A count beyond what was sent is false: the other side is wrong.
    pub fn ack(&mut self, n: u64) -> bool {
        if n > self.sent {
            return false;
        }
        while self.acked() < n {
            if let Some(m) = self.kept.pop_front() {
                self.bytes -= m.len();
            }
        }
        true
    }

    /// Whether the other side, having n, can be sent the rest: n is
    /// neither before what was let go nor beyond what was sent.
    pub fn can_follow(&self, n: u64) -> bool {
        (self.acked()..=self.sent).contains(&n)
    }

    /// Message number n, if it is kept.
    pub fn get(&self, n: u64) -> Option<&Message> {
        let first = self.acked() + 1;
        if n < first {
            return None;
        }
        self.kept.get((n - first) as usize)
    }
}

/// One direction's messages as their receiver counts them, and when they
/// are due to be acknowledged.
#[derive(Debug, Default)]
pub struct Inbox {
    received: u64,
    acked: u64,
    unacked_bytes: usize,
    since: Option<Instant>,
}

impl Inbox {
    /// Starting at n received, as a session taken up again does.
    pub fn at(n: u64) -> Inbox {
        Inbox {
            received: n,
            acked: n,
            ..Inbox::default()
        }
    }

    /// Counts a message of len bytes arriving at now.
    pub fn arrived(&mut self, len: usize, now: Instant) {
        self.received += 1;
        self.unacked_bytes += len;
        self.since.get_or_insert(now);
    }

    /// How many have arrived.
    pub fn received(&self) -> u64 {
        self.received
    }

    /// Whether anything has arrived that has not been acknowledged.
    pub fn owed(&self) -> bool {
        self.received > self.acked
    }

    /// Whether an acknowledgement is due at now: enough has arrived, or the
    /// first unacknowledged message has waited long enough.
    pub fn due(&self, now: Instant) -> bool {
        self.owed()
            && (self.unacked_bytes >= ACK_BYTES
                || self
                    .since
                    .is_some_and(|s| now.duration_since(s) >= ACK_AFTER))
    }

    /// When the next acknowledgement is due, if one will be.
    pub fn due_at(&self) -> Option<Instant> {
        self.since.filter(|_| self.owed()).map(|s| s + ACK_AFTER)
    }

    /// Marks everything arrived as acknowledged, giving the count to send.
    pub fn ack(&mut self) -> u64 {
        self.acked = self.received;
        self.unacked_bytes = 0;
        self.since = None;
        self.received
    }
}

/// One socket's two deflate streams: what this side sends and what it
/// reads. A socket taken up again starts both afresh.
pub struct Codec {
    deflate: Compress,
    inflate: Decompress,
    compress: bool,
    limit: usize,
    /// Bytes of messages as they are, and as they went on the socket, each
    /// way: (out as is, out sent, in as is, in received).
    counts: Counts,
}

/// What a socket has carried: its messages' bytes as they are and as they
/// travelled, each way.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    pub out_plain: u64,
    pub out_wire: u64,
    pub in_plain: u64,
    pub in_wire: u64,
}

impl Codec {
    /// A codec that deflates what it sends when compress, and takes no
    /// message inflating to more than limit bytes.
    pub fn new(compress: bool, limit: usize) -> Codec {
        Codec {
            // Level 5: most of 9's gain on a terminal's output for about
            // half its time.
            deflate: Compress::new(Compression::new(5), false),
            inflate: Decompress::new(false),
            compress,
            limit,
            counts: Counts::default(),
        }
    }

    pub fn counts(&self) -> Counts {
        self.counts
    }

    /// A message as the socket carries it.
    pub fn encode(&mut self, m: &Message) -> Vec<u8> {
        let out = match m {
            Message::Binary(b) => self.data(b'b', b),
            Message::Text(t) => self.data(b't', t.as_bytes()),
            Message::Close(code, why) => {
                let mut out = Vec::with_capacity(3 + why.len());
                out.push(b'c');
                out.extend_from_slice(&code.to_be_bytes());
                out.extend_from_slice(why.as_bytes());
                out
            }
        };
        self.counts.out_plain += m.len() as u64;
        self.counts.out_wire += out.len() as u64;
        out
    }

    /// An acknowledgement of n messages, as the socket carries it.
    pub fn ack(&mut self, n: u64) -> Vec<u8> {
        let mut out = Vec::with_capacity(9);
        out.push(b'a');
        out.extend_from_slice(&n.to_be_bytes());
        self.counts.out_wire += out.len() as u64;
        out
    }

    fn data(&mut self, tag: u8, data: &[u8]) -> Vec<u8> {
        if !self.compress || data.len() < DEFLATE_FROM {
            let mut out = Vec::with_capacity(1 + data.len());
            out.push(tag);
            out.extend_from_slice(data);
            return out;
        }
        let mut out = Vec::with_capacity(1 + data.len() / 2 + 64);
        out.push(tag.to_ascii_uppercase());
        let start = self.deflate.total_in();
        loop {
            if out.len() == out.capacity() {
                out.reserve(out.capacity().max(256));
            }
            let used = (self.deflate.total_in() - start) as usize;
            // Writing to memory cannot fail.
            let _ = self
                .deflate
                .compress_vec(&data[used..], &mut out, FlushCompress::Sync);
            let used = (self.deflate.total_in() - start) as usize;
            if used == data.len() && out.len() < out.capacity() {
                break;
            }
        }
        if out.ends_with(&TAIL) {
            out.truncate(out.len() - TAIL.len());
        }
        out
    }

    /// Reads a message from the socket.
    pub fn decode(&mut self, b: &[u8]) -> Result<Frame, Error> {
        let (&tag, rest) = b
            .split_first()
            .ok_or_else(|| Error("an empty message".into()))?;
        self.counts.in_wire += b.len() as u64;
        let frame = match tag {
            b'a' => {
                let n: [u8; 8] = rest
                    .try_into()
                    .map_err(|_| Error("an acknowledgement of the wrong size".into()))?;
                return Ok(Frame::Ack(u64::from_be_bytes(n)));
            }
            b'b' => Message::Binary(rest.to_vec()),
            b'B' => Message::Binary(self.inflate(rest)?),
            b't' | b'T' => {
                let bytes = if tag == b'T' {
                    self.inflate(rest)?
                } else {
                    rest.to_vec()
                };
                Message::Text(
                    String::from_utf8(bytes).map_err(|_| Error("text that is not UTF-8".into()))?,
                )
            }
            b'c' if rest.len() >= 2 => Message::Close(
                u16::from_be_bytes([rest[0], rest[1]]),
                String::from_utf8_lossy(&rest[2..]).into_owned(),
            ),
            t => return Err(Error(format!("an unknown message ({t:#04x})"))),
        };
        self.counts.in_plain += frame.len() as u64;
        Ok(Frame::Message(frame))
    }

    fn inflate(&mut self, data: &[u8]) -> Result<Vec<u8>, Error> {
        let mut input = Vec::with_capacity(data.len() + TAIL.len());
        input.extend_from_slice(data);
        input.extend_from_slice(&TAIL);
        let mut out = Vec::with_capacity((data.len() * 4).clamp(256, self.limit.max(256)));
        let start = self.inflate.total_in();
        loop {
            if out.len() == out.capacity() {
                if out.len() >= self.limit {
                    return Err(Error("a message larger than allowed".into()));
                }
                out.reserve(out.capacity().min(self.limit - out.len()).max(256));
            }
            let used = (self.inflate.total_in() - start) as usize;
            let status = self
                .inflate
                .decompress_vec(&input[used..], &mut out, FlushDecompress::Sync)
                .map_err(|e| Error(format!("a message that does not inflate: {e}")))?;
            let used = (self.inflate.total_in() - start) as usize;
            if status == Status::StreamEnd {
                return Err(Error("a deflate stream that ended".into()));
            }
            if used == input.len() && out.len() < out.capacity() {
                break;
            }
        }
        if out.len() > self.limit {
            return Err(Error("a message larger than allowed".into()));
        }
        Ok(out)
    }
}

impl fmt::Debug for Codec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Codec")
            .field("compress", &self.compress)
            .field("counts", &self.counts)
            .finish()
    }
}
