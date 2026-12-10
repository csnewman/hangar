//! The WebSockets the app opens to a server: a terminal session's, the
//! Code service's. Reads wait briefly, so one thread can both read and send.
//! A quiet connection is pinged, and one that stops answering is given up,
//! for its owner to dial again.

use std::fmt;
use std::net::TcpStream;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use serde::Deserialize;
use tungstenite::client::IntoClientRequest;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Connector, WebSocket};

use crate::netstats::{Counted, Meter};

pub type Socket = WebSocket<MaybeTlsStream<Counted>>;

/// How long a read waits before the connection looks for something to
/// send: the most a key or a request waits to go.
pub const POLL: Duration = Duration::from_millis(8);

/// How long dialling a server may take, and its answering the WebSocket's
/// handshake. Without them a server that has gone is waited for as long as
/// the system allows a connect (75 s on macOS), and a handshake for ever.
pub const DIAL_WITHIN: Duration = Duration::from_secs(10);
pub const HANDSHAKE_WITHIN: Duration = Duration::from_secs(10);

/// How long a write may make no progress before the connection is taken
/// to be gone.
pub const WRITE_WITHIN: Duration = Duration::from_secs(10);

/// Whether a read error is only the wait running out: WouldBlock on Unix,
/// where TimedOut is the connection itself timing out; TimedOut on Windows.
pub fn idle(e: &tungstenite::Error) -> bool {
    matches!(e, tungstenite::Error::Io(e)
        if e.kind() == std::io::ErrorKind::WouldBlock
            || (cfg!(windows) && e.kind() == std::io::ErrorKind::TimedOut))
}

/// Why a connection was lost, in words.
pub fn lost(e: &tungstenite::Error) -> String {
    use std::io::ErrorKind as K;
    match e {
        tungstenite::Error::Io(e) => match e.kind() {
            K::TimedOut | K::WouldBlock => "the connection timed out".into(),
            K::ConnectionReset => "the connection was reset".into(),
            K::ConnectionAborted | K::BrokenPipe | K::UnexpectedEof => {
                "the connection was closed".into()
            }
            _ => plain(e),
        },
        tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed => {
            "the server closed the connection".into()
        }
        e => e.to_string(),
    }
}

/// Why a socket could not be opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectError {
    /// The server answered, refusing: its HTTP status (0 for a request
    /// that could not be made) and why.
    Refused(u16, String),
    /// The server could not be reached, which may pass.
    Unreachable(String),
}

impl ConnectError {
    /// Whether trying again may succeed: the network, or a server that is
    /// restarting, overloaded, or holding an environment that is not running
    /// yet. A refusal of who is asking or of what is asked for is final.
    pub fn passes(&self) -> bool {
        match self {
            ConnectError::Unreachable(_) => true,
            ConnectError::Refused(status, _) => {
                matches!(status, 408 | 409 | 425 | 429) || *status >= 500
            }
        }
    }
}

impl fmt::Display for ConnectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConnectError::Refused(_, why) | ConnectError::Unreachable(why) => f.write_str(why),
        }
    }
}

impl From<ConnectError> for String {
    fn from(e: ConnectError) -> String {
        e.to_string()
    }
}

/// Opens the WebSocket, through TLS checked as the OS checks it for wss.
pub fn connect(url: &str, auth: &str) -> Result<Socket, ConnectError> {
    open(url, auth, None, crate::netstats::meter_for(url)).map(|(ws, _)| ws)
}

/// Opens the WebSocket, saying wire in Hangar's wire's header when given,
/// with the server's answer in that header, counting what it carries into
/// meter.
fn open(
    url: &str,
    auth: &str,
    wire: Option<String>,
    meter: Option<Arc<Meter>>,
) -> Result<(Socket, Option<String>), ConnectError> {
    let refused = |why: String| ConnectError::Refused(0, why);
    let unreachable = |e: std::io::Error| ConnectError::Unreachable(e.to_string());
    let mut req = url
        .into_client_request()
        .map_err(|e| refused(e.to_string()))?;
    req.headers_mut().insert(
        "Authorization",
        auth.parse().map_err(|_| refused("invalid token".into()))?,
    );
    if let Some(w) = wire {
        req.headers_mut().insert(
            hangar_wire::HEADER,
            w.parse().map_err(|_| refused("invalid header".into()))?,
        );
    }
    let uri = req.uri().clone();
    let host = uri
        .host()
        .ok_or_else(|| refused("URL has no host".into()))?
        .to_string();
    let tls = uri.scheme_str() == Some("wss");
    let port = uri.port_u16().unwrap_or(if tls { 443 } else { 80 });
    let tcp = dial(&host, port)?;
    tcp.set_nodelay(true).map_err(unreachable)?;
    tcp.set_read_timeout(Some(HANDSHAKE_WITHIN))
        .map_err(unreachable)?;
    tcp.set_write_timeout(Some(HANDSHAKE_WITHIN))
        .map_err(unreachable)?;
    let silent = || ConnectError::Unreachable(format!("no response from {host}:{port}"));
    let connector = if tls {
        Connector::Rustls(crate::api::tls_shared(url).map_err(refused)?)
    } else {
        Connector::Plain
    };
    let tcp = Counted::new(tcp, meter);
    let (ws, resp) = tungstenite::client_tls_with_config(req, tcp, None, Some(connector)).map_err(
        |e| match e {
            tungstenite::HandshakeError::Failure(tungstenite::Error::Http(r)) => {
                let body = r
                    .body()
                    .as_ref()
                    .map(|b| String::from_utf8_lossy(b).to_string())
                    .unwrap_or_default();
                #[derive(Deserialize)]
                struct Body {
                    error: String,
                }
                let why = serde_json::from_str::<Body>(&body)
                    .map(|b| b.error)
                    .unwrap_or_else(|_| format!("server returned {}", r.status()));
                ConnectError::Refused(r.status().as_u16(), why)
            }
            // A read or write that waited out HANDSHAKE_WITHIN.
            tungstenite::HandshakeError::Interrupted(_) => silent(),
            tungstenite::HandshakeError::Failure(tungstenite::Error::Io(e))
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                silent()
            }
            e => ConnectError::Unreachable(e.to_string()),
        },
    )?;
    // Reads wait only briefly, so what is typed goes out between them.
    let sock = match ws.get_ref() {
        MaybeTlsStream::Plain(s) => &s.tcp,
        MaybeTlsStream::Rustls(s) => &s.get_ref().tcp,
        _ => return Err(refused("unsupported stream type".into())),
    };
    sock.set_read_timeout(Some(POLL)).map_err(unreachable)?;
    sock.set_write_timeout(Some(WRITE_WITHIN))
        .map_err(unreachable)?;
    let answer = resp
        .headers()
        .get(hangar_wire::HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    Ok((ws, answer))
}

/// Connects to host's first address that answers within DIAL_WITHIN.
fn dial(host: &str, port: u16) -> Result<TcpStream, ConnectError> {
    use std::net::ToSocketAddrs;
    let addrs = (host, port)
        .to_socket_addrs()
        .map_err(|e| ConnectError::Unreachable(e.to_string()))?;
    let mut last = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, DIAL_WITHIN) {
            Ok(tcp) => return Ok(tcp),
            Err(e) => last = Some(e),
        }
    }
    Err(ConnectError::Unreachable(match last {
        Some(e) if e.kind() == std::io::ErrorKind::TimedOut => {
            format!("no response from {host}:{port}")
        }
        Some(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
            format!("{host}:{port} refused the connection")
        }
        Some(e) => plain(&e),
        None => format!("{host} has no address"),
    }))
}

/// An I/O error's message without the system's error number, lower-cased
/// to sit inside a sentence: "network is unreachable".
fn plain(e: &std::io::Error) -> String {
    let s = e.to_string();
    let s = s.split(" (os error").next().unwrap_or(&s);
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_lowercase().chain(c).collect(),
        None => String::new(),
    }
}

/// How long a connection is quiet before it is pinged, and how long a ping
/// has to be answered.
pub const PING_AFTER: Duration = Duration::from_secs(15);
pub const ANSWER_WITHIN: Duration = Duration::from_secs(10);

/// Whether a connection is still there: pinged when nothing has come for a
/// while, and given up when a ping goes unanswered. Timed by the wall
/// clock, which runs on while the machine sleeps (the monotonic one stops),
/// so a connection is checked as soon as the machine wakes.
pub struct Liveness {
    heard: SystemTime,
    pinged: Option<SystemTime>,
}

impl Default for Liveness {
    fn default() -> Self {
        Liveness {
            heard: SystemTime::now(),
            pinged: None,
        }
    }
}

impl Liveness {
    /// Something came: the connection is there.
    pub fn heard(&mut self) {
        self.heard = SystemTime::now();
        self.pinged = None;
    }

    /// What is due at now: Ok(true) to ping, or why the connection is
    /// taken to be gone.
    pub fn due(&mut self, now: SystemTime) -> Result<bool, String> {
        let since = |t: SystemTime| now.duration_since(t).unwrap_or_default();
        match self.pinged {
            Some(p) if since(p) >= ANSWER_WITHIN => {
                Err(format!("no response for {}s", since(self.heard).as_secs()))
            }
            Some(_) => Ok(false),
            None if since(self.heard) >= PING_AFTER => {
                self.pinged = Some(now);
                Ok(true)
            }
            None => Ok(false),
        }
    }

    /// Pings the connection if it is due, or says why it is gone.
    pub fn check(&mut self, ws: &mut Socket) -> Result<(), String> {
        if self.due(SystemTime::now())? {
            ws.send(tungstenite::Message::Ping(Vec::new().into()))
                .map_err(|e| lost(&e))?;
        }
        Ok(())
    }
}

pub use hangar_wire::Message;
use hangar_wire::{Codec, Frame, Inbox, Outbox};

/// The largest message the app takes from a server: a whole file's shared
/// document, as the Code service sends one on first sync.
const LIMIT: usize = (64 << 20) + 16;

/// A socket to a server that carries on across drops when the server
/// speaks Hangar's wire (crates/wire): what each side sends is numbered and
/// kept until the other has it, so another socket takes up where one left
/// off, and travels compressed. With a server that does not speak it, a
/// plain WebSocket, whose loss ends it.
pub struct Wire {
    ws: Option<Socket>,
    auth: String,
    live: Liveness,
    session: Option<Session>,
    /// What it carries is counted into, by the environment and kind its
    /// URL names (netstats).
    meter: Option<Arc<Meter>>,
    /// Whether the server ended the socket, so its going is no loss.
    ended_there: bool,
}

/// What the wire keeps across its sockets.
struct Session {
    /// Where the session is taken up again.
    resume: String,
    out: Outbox,
    inbox: Inbox,
    codec: Codec,
    /// The next of out's messages to go on the socket.
    next: u64,
    /// Whether the server has ended it, or refused to take it up again.
    ended: bool,
}

/// Whether the app asks for the wire, and for a terminal's output from
/// where it had read: always, unless HANGAR_WIRE=0 says otherwise, which
/// gives plain sockets and whole replays to compare them with.
pub fn wire_wanted() -> bool {
    static WANTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *WANTED.get_or_init(|| std::env::var("HANGAR_WIRE").map_or(true, |v| v != "0"))
}

impl Wire {
    /// Opens a socket to url, asking for the wire.
    pub fn connect(url: &str, auth: &str) -> Result<Wire, ConnectError> {
        let offer = wire_wanted().then(hangar_wire::offer);
        let meter = crate::netstats::meter_for(url);
        let (ws, answer) = open(url, auth, offer, meter.clone())?;
        let session = answer
            .as_deref()
            .and_then(hangar_wire::parse)
            .filter(|token| !token.is_empty())
            .and_then(|token| {
                Some(Session {
                    resume: resume_url(url, token)?,
                    out: Outbox::default(),
                    inbox: Inbox::default(),
                    codec: Codec::new(true, LIMIT),
                    next: 1,
                    ended: false,
                })
            });
        if let Some(m) = &meter {
            m.opened(session.is_some());
        }
        Ok(Wire {
            ws: Some(ws),
            auth: auth.to_string(),
            live: Liveness::default(),
            session,
            meter,
            ended_there: false,
        })
    }

    /// Drops the socket, lost for why: counted as a loss unless the server
    /// ended it.
    fn lose(&mut self, why: &str) {
        if self.ws.take().is_some()
            && let Some(m) = &self.meter
        {
            if self.ended_there {
                m.closed();
            } else {
                m.dropped(why);
            }
        }
    }

    /// Whether the server speaks the wire.
    pub fn is_wire(&self) -> bool {
        self.session.is_some()
    }

    /// Whether a lost socket can be taken up again.
    pub fn resumable(&self) -> bool {
        self.session.as_ref().is_some_and(|s| !s.ended)
    }

    /// What the wire has carried, its messages' bytes as they are and as
    /// they travelled; none for a plain socket.
    pub fn counts(&self) -> Option<hangar_wire::Counts> {
        self.session.as_ref().map(|s| s.codec.counts())
    }

    /// Sends a message: with the wire, kept to go when a socket is up, if
    /// none is; without it, an error if none is.
    pub fn send(&mut self, m: Message) -> Result<(), String> {
        if let Some(meter) = &self.meter {
            meter.sent_plain(m.len());
        }
        let Some(s) = self.session.as_mut() else {
            let ws = self.ws.as_mut().ok_or("not connected")?;
            let r = match m {
                Message::Binary(b) => ws.write(tungstenite::Message::Binary(b.into())),
                Message::Text(t) => ws.write(tungstenite::Message::Text(t.into())),
                Message::Close(..) => ws.close(None),
            };
            if let Err(e) = r {
                let why = lost(&e);
                self.lose(&why);
                return Err(why);
            }
            return Ok(());
        };
        s.out.push(m);
        self.write_kept()
    }

    /// Writes what is kept and not yet on this socket, with an
    /// acknowledgement if one is owed.
    fn write_kept(&mut self) -> Result<(), String> {
        let (Some(ws), Some(s)) = (self.ws.as_mut(), self.session.as_mut()) else {
            return Ok(());
        };
        if s.next > s.out.sent() {
            return Ok(());
        }
        let mut r = Ok(());
        if s.inbox.owed() {
            let ack = s.codec.ack(s.inbox.ack());
            r = ws.write(tungstenite::Message::Binary(ack.into()));
        }
        while r.is_ok() && s.next <= s.out.sent() {
            let Some(m) = s.out.get(s.next) else { break };
            let b = s.codec.encode(m);
            r = ws.write(tungstenite::Message::Binary(b.into()));
            s.next += 1;
        }
        if let Err(e) = r {
            let why = lost(&e);
            self.lose(&why);
            return Err(why);
        }
        Ok(())
    }

    /// The next message, if one comes within POLL: none, else. Pings the
    /// socket while it is quiet, and sends what is owed. An error is the
    /// socket lost, which resume may take up again.
    pub fn read(&mut self) -> Result<Option<Message>, String> {
        let r = self.take();
        match &r {
            Err(why) => {
                let why = why.clone();
                self.lose(&why);
            }
            Ok(Some(m)) => {
                if let Some(meter) = &self.meter {
                    meter.received_plain(m.len());
                }
                if matches!(m, Message::Close(..)) {
                    self.ended_there = true;
                }
            }
            Ok(None) => {}
        }
        r
    }

    fn take(&mut self) -> Result<Option<Message>, String> {
        let ws = self.ws.as_mut().ok_or("not connected")?;
        self.live.check(ws)?;
        if let Some(s) = self.session.as_mut()
            && s.inbox.due(Instant::now())
        {
            let ack = s.codec.ack(s.inbox.ack());
            ws.write(tungstenite::Message::Binary(ack.into()))
                .map_err(|e| lost(&e))?;
        }
        let _ = ws.flush();
        let msg = match ws.read() {
            Ok(m) => m,
            Err(e) if idle(&e) => return Ok(None),
            Err(e) => return Err(lost(&e)),
        };
        self.live.heard();
        let Some(s) = self.session.as_mut() else {
            return Ok(match msg {
                tungstenite::Message::Binary(b) => Some(Message::Binary(b.to_vec())),
                tungstenite::Message::Text(t) => Some(Message::Text(t.to_string())),
                tungstenite::Message::Close(f) => Some(close_of(f)),
                _ => None,
            });
        };
        let b = match msg {
            tungstenite::Message::Binary(b) => b,
            tungstenite::Message::Close(f) => {
                let Message::Close(_, why) = close_of(f) else {
                    unreachable!()
                };
                let why = if why.is_empty() {
                    "the server closed the connection".to_string()
                } else {
                    why
                };
                return Err(why);
            }
            _ => return Ok(None),
        };
        match s.codec.decode(&b) {
            Ok(Frame::Ack(n)) => {
                if !s.out.ack(n) {
                    s.ended = true;
                    return Err("the server acknowledged what was not sent".into());
                }
                Ok(None)
            }
            Ok(Frame::Message(m)) => {
                s.inbox.arrived(b.len(), Instant::now());
                if matches!(m, Message::Close(..)) {
                    // The server has ended the session: it hears at once
                    // that this side has everything.
                    s.ended = true;
                    let ack = s.codec.ack(s.inbox.ack());
                    let _ = ws.send(tungstenite::Message::Binary(ack.into()));
                    let _ = ws.close(None);
                    let _ = ws.flush();
                }
                Ok(Some(m))
            }
            Err(e) => {
                s.ended = true;
                Err(e.0)
            }
        }
    }

    /// Takes the session up again on another socket, sending what the
    /// server lacks. A refusal means it cannot be: the server has ended it,
    /// and resumable is false.
    pub fn resume(&mut self) -> Result<(), ConnectError> {
        let s = self
            .session
            .as_mut()
            .filter(|s| !s.ended)
            .ok_or_else(|| ConnectError::Refused(0, "the session has ended".into()))?;
        let has = s.inbox.received();
        let meter = self.meter.clone();
        if let Some(mut ws) = self.ws.take() {
            let _ = ws.close(None);
            if let Some(m) = &meter {
                m.closed();
            }
        }
        let (ws, answer) = match open(&s.resume, &self.auth, Some(hangar_wire::with(has)), meter) {
            Ok(x) => x,
            Err(e) => {
                if !e.passes() {
                    s.ended = true;
                }
                return Err(e);
            }
        };
        let theirs = answer
            .as_deref()
            .and_then(hangar_wire::parse)
            .and_then(|a| a.parse::<u64>().ok());
        let Some(theirs) = theirs.filter(|&n| s.out.ack(n)) else {
            s.ended = true;
            return Err(ConnectError::Refused(
                0,
                "the server's answer does not follow from what was sent".into(),
            ));
        };
        s.codec = Codec::new(true, LIMIT);
        s.inbox = Inbox::at(has);
        s.next = theirs + 1;
        self.ws = Some(ws);
        self.live = Liveness::default();
        if let Some(m) = &self.meter {
            m.resumed();
        }
        self.write_kept().map_err(ConnectError::Unreachable)
    }

    /// What the socket's carrying is counted into.
    pub fn meter(&self) -> Option<&Arc<Meter>> {
        self.meter.as_ref()
    }

    /// Ends the socket for good, telling the server.
    pub fn close(&mut self) {
        if self.session.is_some() {
            let _ = self.send(Message::Close(1000, String::new()));
        }
        if let Some(mut ws) = self.ws.take() {
            let _ = ws.close(None);
            let _ = ws.flush();
            if let Some(m) = &self.meter {
                m.closed();
            }
        }
    }
}

impl Drop for Wire {
    fn drop(&mut self) {
        if self.ws.take().is_some()
            && let Some(m) = &self.meter
        {
            m.closed();
        }
    }
}

/// A WebSocket's close as a message.
fn close_of(f: Option<tungstenite::protocol::CloseFrame>) -> Message {
    match f {
        Some(f) => Message::Close(u16::from(f.code), f.reason.to_string()),
        None => Message::Close(1005, String::new()),
    }
}

/// Where a session opened at url is taken up again: the client API's wire
/// path on the same server.
fn resume_url(url: &str, token: &str) -> Option<String> {
    let at = url.find("/api/v1/")?;
    Some(format!("{}/api/v1/wire/{token}", &url[..at]))
}
