//! A connection to one of an environment's terminal sessions: the client
//! API's terminal WebSocket (api/client.yaml), on a thread
//! of its own. A connection that drops, or stops answering (as one does
//! across the machine's sleep), is taken up again where it left off over
//! Hangar's wire (crates/wire), what was typed meanwhile sent then; when
//! that cannot be, it is dialled again to the same session, which runs on
//! in the environment meanwhile, asking only for the output it has not
//! read. Paused, out of sight in Low Data Mode, its socket is closed and
//! the session runs on; carrying on dials again the same way.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::api::Client;
use crate::ws::{ConnectError, Message, Wire};

/// What the session says.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// Attached: the session, and how many bytes of the output that follows
    /// replay its past, which must not be answered. Attached again after a
    /// reconnection, the past is replayed again, from the start of what the
    /// session keeps; or when resumed, only what was not read before,
    /// following on from what is on the screen.
    Attached {
        session: String,
        title: String,
        history: usize,
        resumed: bool,
        /// Whether this connection holds the size.
        owner: bool,
    },
    /// What the shell wrote.
    Output(Vec<u8>),
    /// The terminal's size, how many windows have it open, and whether
    /// this connection holds the size.
    Size {
        cols: u16,
        rows: u16,
        viewers: u16,
        owner: bool,
    },
    /// The connection was lost, and is dialled again in the time given,
    /// or at once when told to Retry.
    Reconnecting { why: String, retry_in: Duration },
    /// Dialling again, after Reconnecting.
    Redialling,
    /// The connection was taken up again where it left off: nothing was
    /// lost either way.
    Resumed,
    /// Paused, as asked: the socket is closed until told to carry on.
    Paused,
    /// The shell exited, with its status.
    Exited(i32),
    /// The session cannot be reached: the server refused it.
    Failed(String),
}

/// What is sent to the session.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Input(Vec<u8>),
    /// Take the size, at this window's.
    Resize(u16, u16),
    /// The size this window would have the terminal: its size while this
    /// connection holds it.
    Prefer(u16, u16),
    /// Dial again now, rather than when the wait after a lost connection
    /// ends.
    Retry,
    /// Close the socket, leaving the session running, until Unpause; what
    /// is typed meanwhile is dropped.
    Pause,
    /// Dial again after Pause, for the output missed meanwhile.
    Unpause,
    Close,
}

/// A session's connection, ending when this is dropped.
pub struct Connection {
    tx: Sender<Command>,
}

impl Connection {
    pub fn send(&self, c: Command) {
        let _ = self.tx.send(c);
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        let _ = self.tx.send(Command::Close);
    }
}

/// The first wait before dialling again, and the longest: a terminal is
/// in front of someone, so it is tried often.
const RETRY_FIRST: Duration = Duration::from_millis(500);
const RETRY_MAX: Duration = Duration::from_secs(10);

/// How a connection ended.
enum End {
    /// Closed here, or the shell exited: nothing more to do.
    Done,
    /// Lost, after it had attached or before: worth dialling again.
    Lost { attached: bool, why: String },
    /// Closed here, to be dialled again when told to carry on.
    Paused,
}

/// How carrying a connection ended.
enum Carried {
    Done,
    /// Lost, and not to be taken up again: why.
    Lost(String),
    Paused,
}

/// Where the connection has read the session's output to: its session's
/// position, when the agent says, plus what has come since.
#[derive(Default)]
struct Read {
    session: Option<String>,
    at: Option<u64>,
}

/// Attaches to an environment's terminal session, or starts a new one at
/// cols by rows, telling events what it says until it ends or events
/// returns false, and attaching again to the same session whenever the
/// connection is lost.
pub fn attach(
    client: &Client,
    env: &str,
    session: Option<&str>,
    cols: u16,
    rows: u16,
    events: impl Fn(Event) -> bool + Send + 'static,
) -> Connection {
    attach_in(client, env, session, None, None, cols, rows, events)
}

/// As attach, a new session starting in dir, its shell told it runs in
/// the terminal emulator term names, and that version.
#[allow(clippy::too_many_arguments)]
pub fn attach_in(
    client: &Client,
    env: &str,
    session: Option<&str>,
    dir: Option<&str>,
    term: Option<(String, String)>,
    cols: u16,
    rows: u16,
    events: impl Fn(Event) -> bool + Send + 'static,
) -> Connection {
    let (client, env) = (client.clone(), env.to_string());
    let dir = dir.map(str::to_string);
    let mut read = Read {
        session: session.map(str::to_string),
        at: None,
    };
    let (tx, rx) = mpsc::channel();
    thread::Builder::new()
        .name("terminal".into())
        .spawn(move || {
            let mut size = (cols, rows);
            let mut wait = RETRY_FIRST;
            loop {
                // The folder is the new session's; attached again, it is
                // the session's own.
                let dir = dir.as_deref().filter(|_| read.session.is_none());
                let term = term.as_ref().map(|(n, v)| (n.as_str(), v.as_str()));
                let since = read
                    .at
                    .filter(|_| read.session.is_some() && crate::ws::wire_wanted());
                let (url, auth) = client.terminal_socket_in(
                    &env,
                    read.session.as_deref(),
                    size.0,
                    size.1,
                    dir,
                    term,
                    since,
                );
                let meter = crate::netstats::meter_for(&url);
                let why = match Wire::connect(&url, &auth) {
                    Ok(mut wire) => {
                        match carry(&mut wire, &rx, &events, &mut read, &mut size, &mut wait) {
                            Ok(Carried::Done) => return,
                            Ok(Carried::Lost(why)) => why,
                            Ok(Carried::Paused) => {
                                if !held(&rx, &events, &mut size, meter.as_deref()) {
                                    return;
                                }
                                wait = RETRY_FIRST;
                                continue;
                            }
                            Err(e) => {
                                events(Event::Failed(e.to_string()));
                                return;
                            }
                        }
                    }
                    Err(e) if e.passes() => e.to_string(),
                    Err(e) => {
                        events(Event::Failed(e.to_string()));
                        return;
                    }
                };
                if !events(Event::Reconnecting {
                    why,
                    retry_in: wait,
                }) {
                    return;
                }
                let woke = pause(wait, &rx, &mut size, None);
                if woke == Woke::Paused {
                    if !held(&rx, &events, &mut size, meter.as_deref()) {
                        return;
                    }
                    wait = RETRY_FIRST;
                    continue;
                }
                if woke == Woke::Closed || !events(Event::Redialling) {
                    return;
                }
                // Asked to retry, the waits start short again.
                wait = match woke {
                    Woke::Retry => RETRY_FIRST,
                    _ => (wait * 2).min(RETRY_MAX),
                };
            }
        })
        .expect("starting a terminal's connection");
    Connection { tx }
}

/// Waits while paused, telling events, until told to carry on (true) or
/// to close, keeping the size asked for; the meter counts the pause.
fn held(
    rx: &Receiver<Command>,
    events: &impl Fn(Event) -> bool,
    size: &mut (u16, u16),
    meter: Option<&crate::netstats::Meter>,
) -> bool {
    if !events(Event::Paused) {
        return false;
    }
    if let Some(m) = meter {
        m.paused(true);
    }
    let on = loop {
        match rx.recv() {
            Ok(Command::Unpause) => break true,
            Ok(Command::Close) | Err(_) => break false,
            Ok(Command::Resize(c, r) | Command::Prefer(c, r)) => *size = (c, r),
            Ok(_) => {}
        }
    };
    if let Some(m) = meter {
        m.paused(false);
    }
    on && events(Event::Redialling)
}

/// Runs a connection, taking it up again over the wire each time it is
/// lost while it can be, until it ends for good, is paused, or is lost
/// and cannot be taken up again.
fn carry(
    wire: &mut Wire,
    rx: &Receiver<Command>,
    events: &impl Fn(Event) -> bool,
    read: &mut Read,
    size: &mut (u16, u16),
    wait: &mut Duration,
) -> Result<Carried, ConnectError> {
    let mut attached = false;
    loop {
        let why = match run(wire, rx, events, read, size, attached)? {
            End::Done => return Ok(Carried::Done),
            End::Paused => return Ok(Carried::Paused),
            End::Lost { attached: a, why } => {
                attached = a;
                if a {
                    *wait = RETRY_FIRST;
                }
                why
            }
        };
        if !wire.resumable() {
            return Ok(Carried::Lost(why));
        }
        // Taken up again, as often as it may be, until the server says
        // the session is gone.
        let mut why = why;
        loop {
            if !events(Event::Reconnecting {
                why: why.clone(),
                retry_in: *wait,
            }) {
                return Ok(Carried::Done);
            }
            let woke = pause(*wait, rx, size, Some(wire));
            if woke == Woke::Paused {
                wire.close();
                return Ok(Carried::Paused);
            }
            if woke == Woke::Closed || !events(Event::Redialling) {
                wire.close();
                return Ok(Carried::Done);
            }
            *wait = match woke {
                Woke::Retry => RETRY_FIRST,
                _ => (*wait * 2).min(RETRY_MAX),
            };
            match wire.resume() {
                Ok(()) => {
                    *wait = RETRY_FIRST;
                    if !events(Event::Resumed) {
                        wire.close();
                        return Ok(Carried::Done);
                    }
                    break;
                }
                Err(e) if wire.resumable() => why = e.to_string(),
                // Gone: attached afresh, at once.
                Err(_) => {
                    *wait = RETRY_FIRST;
                    return Ok(Carried::Lost(why));
                }
            }
        }
    }
}

/// How a wait before dialling again ended.
#[derive(PartialEq)]
enum Woke {
    Elapsed,
    Retry,
    Paused,
    Closed,
}

/// Waits before dialling again, keeping the size asked for, until the wait
/// ends, Retry or the connection is closed. What is typed meanwhile goes
/// to wire, which sends it once it is taken up again; with no wire to take
/// up, it is dropped, not sent late.
fn pause(
    wait: Duration,
    rx: &Receiver<Command>,
    size: &mut (u16, u16),
    mut wire: Option<&mut Wire>,
) -> Woke {
    let until = Instant::now() + wait;
    loop {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Woke::Elapsed;
        }
        let c = match rx.recv_timeout(left) {
            Ok(Command::Retry) => return Woke::Retry,
            Ok(Command::Pause) => return Woke::Paused,
            Ok(Command::Close) | Err(RecvTimeoutError::Disconnected) => return Woke::Closed,
            Err(RecvTimeoutError::Timeout) => return Woke::Elapsed,
            Ok(c) => c,
        };
        if let Command::Resize(c, r) | Command::Prefer(c, r) = c {
            *size = (c, r);
        }
        if let Some(w) = wire.as_deref_mut() {
            let _ = send(w, c, size);
        }
    }
}

/// The attach's reply, the socket's first message.
#[derive(Deserialize)]
struct Reply {
    #[serde(default)]
    err: String,
    session: Option<Attached>,
    #[serde(default)]
    history: usize,
    #[serde(default)]
    owner: bool,
    /// Where in the session's output what follows starts, from an agent
    /// that says.
    from: Option<u64>,
    /// Whether what follows carries on from where the client had read to.
    #[serde(default)]
    resumed: bool,
}

#[derive(Deserialize)]
struct Attached {
    id: String,
    #[serde(default)]
    title: String,
}

/// One connection, until it ends or is lost: attached says whether it has
/// attached already, as one taken up again has; a refusal is the Err.
fn run(
    wire: &mut Wire,
    rx: &Receiver<Command>,
    events: &impl Fn(Event) -> bool,
    read: &mut Read,
    size: &mut (u16, u16),
    mut attached: bool,
) -> Result<End, ConnectError> {
    let lost = |attached: bool, why: String| Ok(End::Lost { attached, why });
    loop {
        // What is to be sent first, then what has come.
        loop {
            let c = match rx.try_recv() {
                Ok(Command::Retry | Command::Unpause) => continue,
                Ok(Command::Pause) => {
                    wire.close();
                    return Ok(End::Paused);
                }
                Ok(Command::Close) | Err(TryRecvError::Disconnected) => {
                    wire.close();
                    return Ok(End::Done);
                }
                Err(TryRecvError::Empty) => break,
                Ok(c) => c,
            };
            if let Err(why) = send(wire, c, size) {
                return lost(attached, why);
            }
        }
        let msg = match wire.read() {
            Ok(Some(m)) => m,
            Ok(None) => continue,
            Err(why) => return lost(attached, why),
        };
        let event = match msg {
            Message::Text(t) => {
                let r: Reply = match serde_json::from_str(&t) {
                    Ok(r) => r,
                    Err(e) => return lost(attached, e.to_string()),
                };
                if !r.err.is_empty() {
                    // Refused once attached: the session is gone.
                    return Err(ConnectError::Refused(0, r.err));
                }
                match r.session {
                    Some(a) => {
                        attached = true;
                        if read.session.as_deref() != Some(a.id.as_str()) {
                            read.at = None;
                        }
                        read.session = Some(a.id.clone());
                        read.at = r.from;
                        Event::Attached {
                            session: a.id,
                            title: a.title,
                            history: r.history,
                            resumed: r.resumed,
                            owner: r.owner,
                        }
                    }
                    None => continue,
                }
            }
            Message::Binary(b) if !b.is_empty() => {
                let p = &b[1..];
                match b[0] {
                    b'o' => {
                        if let Some(at) = read.at.as_mut() {
                            *at += p.len() as u64;
                        }
                        Event::Output(p.to_vec())
                    }
                    b's' if p.len() == 7 => Event::Size {
                        cols: u16::from_be_bytes([p[0], p[1]]),
                        rows: u16::from_be_bytes([p[2], p[3]]),
                        viewers: u16::from_be_bytes([p[4], p[5]]),
                        owner: p[6] == 1,
                    },
                    b'x' => {
                        let code = p
                            .get(..4)
                            .map_or(0, |c| i32::from_be_bytes([c[0], c[1], c[2], c[3]]));
                        events(Event::Exited(code));
                        wire.close();
                        return Ok(End::Done);
                    }
                    _ => continue,
                }
            }
            Message::Close(_, why) => {
                let why = if why.is_empty() {
                    "the server closed the connection".to_string()
                } else {
                    why
                };
                return lost(attached, why);
            }
            _ => continue,
        };
        if !events(event) {
            wire.close();
            return Ok(End::Done);
        }
    }
}

/// Sends a command as its frame; a size, to take (r) or as this window's
/// (p), kept for the next dial.
fn send(wire: &mut Wire, c: Command, size: &mut (u16, u16)) -> Result<(), String> {
    let (typ, payload) = match c {
        Command::Input(b) => (b'i', b),
        Command::Resize(c, r) => (b'r', sized((c, r), size)),
        Command::Prefer(c, r) => (b'p', sized((c, r), size)),
        Command::Retry | Command::Pause | Command::Unpause | Command::Close => return Ok(()),
    };
    let mut b = Vec::with_capacity(payload.len() + 1);
    b.push(typ);
    b.extend_from_slice(&payload);
    wire.send(Message::Binary(b))
}

fn sized((c, r): (u16, u16), size: &mut (u16, u16)) -> Vec<u8> {
    *size = (c, r);
    let mut p = c.to_be_bytes().to_vec();
    p.extend_from_slice(&r.to_be_bytes());
    p
}
