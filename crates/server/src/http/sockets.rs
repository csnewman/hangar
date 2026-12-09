//! The sockets that reach into environments (terminals, Code, desktops) as
//! their bridges see them: a [`Socket`] to send messages to and take them
//! from, whatever carries it.
//!
//! A client that asks for Hangar's wire (crates/wire) gets a session that
//! outlives its WebSocket: every message numbered, kept until the client
//! has it, and compressed. When the WebSocket drops, the session waits
//! [`KEEP_DETACHED`] for the client to take it up again at
//! `/api/v1/wire/{token}`, its bridge and what that holds in the
//! environment carrying on meanwhile, and what the bridge sends kept for
//! the client, up to [`KEEP_BYTES`]. Any other client's WebSocket carries
//! its socket as it is, for as long as it lasts.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, Once};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::ws::{CloseFrame, Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::request::Parts;
use axum::http::{HeaderValue, StatusCode};
use axum::response::Response;
use axum::routing::get;
use futures_util::SinkExt;
use hangar_wire::{Codec, Frame, HEADER, Inbox, Message, Outbox};
use rand::RngCore;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{ApiError, Shared, Signed};

/// How long a session whose WebSocket dropped waits for its client.
pub const KEEP_DETACHED: Duration = Duration::from_secs(300);

/// How much a session keeps that its client has not acknowledged: a bridge
/// sending more waits, and stops reading the environment meanwhile.
pub const KEEP_BYTES: usize = 4 << 20;

/// How often a socket is pinged, and how soon its pong must come back: a
/// laptop shut or a network gone leaves a socket nothing at the other end
/// will close, and what it holds in the environment would be held for good.
const PING: Duration = Duration::from_secs(20);

/// How often sessions are looked over for those to end.
const SWEEP: Duration = Duration::from_secs(10);

/// The most a carrier sends of what is kept before it looks at the client
/// again.
const BATCH: usize = 256 << 10;

pub fn client() -> Router<Shared> {
    Router::new().route("/wire/{token}", get(resume))
}

/// How a bridge's socket is carried.
#[derive(Debug, Clone, Copy)]
pub struct Carry {
    /// Whether the wire deflates what is sent: not for what comes
    /// compressed already.
    pub compress: bool,
    /// The largest message the client may send.
    pub limit: usize,
    /// Whether a plain WebSocket answers the text "ping" with "pong", for
    /// a browser, which cannot see a socket's own pings.
    pub answer_pings: bool,
    /// Whether the socket is pinged, and dropped when it does not answer.
    pub ping: bool,
}

/// Whether a request asks for Hangar's wire.
pub fn wants_wire(parts: &Parts) -> bool {
    parts
        .headers
        .get(HEADER)
        .and_then(|v| v.to_str().ok())
        .and_then(hangar_wire::parse)
        .is_some()
}

/// Answers an upgrade with a socket for bridge, carried by Hangar's wire
/// when wire, by the WebSocket alone otherwise.
pub fn serve<F, Fut>(
    app: &Shared,
    owner: Uuid,
    wire: bool,
    ws: WebSocketUpgrade,
    carry: Carry,
    bridge: F,
) -> Response
where
    F: FnOnce(Socket) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    if !wire {
        return ws.on_upgrade(move |ws| async move {
            let (to_bridge, rx) = mpsc::channel(64);
            let (tx, from_bridge) = mpsc::channel(64);
            let socket = Socket {
                rx,
                out: Out::Plain(tx),
            };
            tokio::join!(bridge(socket), plain(ws, to_bridge, from_bridge, carry));
        });
    }
    let (session, socket) = app.sockets.open(owner, carry);
    // The bridge starts at once, what it sends kept until the socket is
    // up: it is the session's, not the WebSocket's.
    tokio::spawn(bridge(socket));
    let token = session.token.clone();
    let mut resp = ws.on_upgrade(move |ws| carry_wire(session, ws, 1, 0));
    if let Ok(v) = HeaderValue::from_str(&hangar_wire::with(token)) {
        resp.headers_mut().insert(HEADER, v);
    }
    resp
}

/// A bridge's end of a socket.
pub struct Socket {
    rx: mpsc::Receiver<Message>,
    out: Out,
}

enum Out {
    Plain(mpsc::Sender<Message>),
    Wire { session: Arc<Session>, closed: bool },
}

impl Socket {
    /// Sends a message to the client, waiting while the client is behind;
    /// false once the socket has ended.
    pub async fn send(&mut self, m: Message) -> bool {
        match &self.out {
            Out::Plain(tx) => tx.send(m).await.is_ok(),
            Out::Wire { session, .. } => session.send(m).await,
        }
    }

    /// The client's next message; none once the socket has ended.
    pub async fn recv(&mut self) -> Option<Message> {
        match &self.out {
            Out::Plain(_) => self.rx.recv().await,
            Out::Wire { session, .. } => {
                let ended = session.ended.clone();
                tokio::select! {
                    m = self.rx.recv() => m,
                    _ = ended.cancelled() => None,
                }
            }
        }
    }

    /// Ends the socket, telling the client code and why.
    pub async fn close(mut self, code: u16, why: &str) {
        let m = Message::Close(code, why.to_string());
        match &mut self.out {
            Out::Plain(tx) => {
                let _ = tx.send(m).await;
            }
            Out::Wire { session, closed } => {
                *closed = true;
                session.finish(m);
            }
        }
    }
}

impl Drop for Socket {
    /// A bridge that ends without saying how ends the socket normally.
    fn drop(&mut self) {
        if let Out::Wire {
            session,
            closed: false,
        } = &self.out
        {
            session.finish(Message::Close(1000, String::new()));
        }
    }
}

/// The sessions of the clients speaking Hangar's wire.
pub struct Hub {
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    sweeping: Once,
}

impl Default for Hub {
    fn default() -> Hub {
        Hub {
            sessions: Mutex::default(),
            sweeping: Once::new(),
        }
    }
}

impl Hub {
    fn open(self: &Arc<Self>, owner: Uuid, carry: Carry) -> (Arc<Session>, Socket) {
        self.sweeping.call_once(|| {
            let hub = Arc::downgrade(self);
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(SWEEP);
                loop {
                    tick.tick().await;
                    let Some(hub) = hub.upgrade() else { return };
                    hub.sweep();
                }
            });
        });
        let mut token = [0u8; 24];
        rand::thread_rng().fill_bytes(&mut token);
        let token: String = token.iter().map(|b| format!("{b:02x}")).collect();
        let (to_bridge, rx) = mpsc::channel(64);
        let session = Arc::new(Session {
            token: token.clone(),
            owner,
            carry,
            state: Mutex::new(Kept {
                out: Outbox::default(),
                received: 0,
                carrier: 1,
                attached: false,
                left: Instant::now(),
                done: false,
            }),
            changed: watch::Sender::new(0),
            to_bridge,
            ended: CancellationToken::new(),
        });
        self.sessions.lock().unwrap().insert(token, session.clone());
        let socket = Socket {
            rx,
            out: Out::Wire {
                session: session.clone(),
                closed: false,
            },
        };
        (session, socket)
    }

    fn find(&self, token: &str) -> Option<Arc<Session>> {
        self.sessions.lock().unwrap().get(token).cloned()
    }

    /// Ends the sessions whose clients have not come back in time, and
    /// forgets those that have ended.
    fn sweep(&self) {
        let now = Instant::now();
        self.sessions.lock().unwrap().retain(|_, s| {
            if s.ended.is_cancelled() {
                return false;
            }
            let st = s.state();
            if !st.attached && now.duration_since(st.left) >= KEEP_DETACHED {
                drop(st);
                s.ended.cancel();
                return false;
            }
            true
        });
    }
}

/// A socket carried by Hangar's wire, kept across its WebSockets.
pub struct Session {
    token: String,
    owner: Uuid,
    carry: Carry,
    state: Mutex<Kept>,
    /// Moved on at every change a carrier, or a bridge waiting to send,
    /// looks for.
    changed: watch::Sender<u64>,
    to_bridge: mpsc::Sender<Message>,
    ended: CancellationToken,
}

struct Kept {
    /// What the bridge has sent, kept until the client has it.
    out: Outbox,
    /// How many of the client's messages have gone to the bridge.
    received: u64,
    /// Which carrier is the session's: a carrier that finds another
    /// number has been replaced and leaves it alone.
    carrier: u64,
    attached: bool,
    /// When the last carrier left, or the session began.
    left: Instant,
    /// Whether the bridge has sent its end.
    done: bool,
}

impl Session {
    fn state(&self) -> MutexGuard<'_, Kept> {
        self.state.lock().unwrap()
    }

    fn changed(&self) {
        self.changed.send_modify(|n| *n = n.wrapping_add(1));
    }

    async fn send(&self, m: Message) -> bool {
        let mut changed = self.changed.subscribe();
        loop {
            changed.borrow_and_update();
            if self.ended.is_cancelled() {
                return false;
            }
            {
                let mut st = self.state();
                if st.done {
                    return false;
                }
                if st.out.kept_bytes() < KEEP_BYTES {
                    st.out.push(m);
                    drop(st);
                    self.changed();
                    return true;
                }
            }
            tokio::select! {
                r = changed.changed() => if r.is_err() { return false },
                _ = self.ended.cancelled() => return false,
            }
        }
    }

    /// The bridge's last message: kept whatever the client has yet to take.
    fn finish(&self, m: Message) {
        let mut st = self.state();
        if !st.done {
            st.out.push(m);
            st.done = true;
        }
        drop(st);
        self.changed();
    }

    /// A client taking the session up again, having has of its messages:
    /// the new carrier's number and how many of the client's the session
    /// has, or none when what the client lacks has been let go.
    fn take_up(&self, has: u64) -> Option<(u64, u64)> {
        let mut st = self.state();
        if self.ended.is_cancelled() || !st.out.can_follow(has) {
            return None;
        }
        st.out.ack(has);
        st.carrier += 1;
        st.attached = false;
        st.left = Instant::now();
        let taken = (st.carrier, st.received);
        drop(st);
        self.changed();
        Some(taken)
    }
}

/// Takes a session up again: the client says in the wire's header how many
/// of the session's messages it has, and is told how many of its own the
/// session has.
async fn resume(
    State(app): State<Shared>,
    s: Signed,
    Path(token): Path<String>,
    mut parts: Parts,
) -> Result<Response, ApiError> {
    let has = parts
        .headers
        .get(HEADER)
        .and_then(|v| v.to_str().ok())
        .and_then(hangar_wire::parse)
        .and_then(|a| a.parse::<u64>().ok())
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::BAD_REQUEST,
                "taking a socket up again needs the hangar-wire header",
            )
        })?;
    let gone = || ApiError::not_found("socket");
    let session = app
        .sockets
        .find(&token)
        .filter(|x| x.owner == s.principal.user_id)
        .ok_or_else(gone)?;
    let ws = <WebSocketUpgrade as axum::extract::FromRequestParts<Shared>>::from_request_parts(
        &mut parts, &app,
    )
    .await
    .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.body_text()))?;
    let (carrier, received) = session.take_up(has).ok_or_else(gone)?;
    let mut resp = ws.on_upgrade(move |ws| carry_wire(session, ws, carrier, has));
    if let Ok(v) = HeaderValue::from_str(&hangar_wire::with(received)) {
        resp.headers_mut().insert(HEADER, v);
    }
    Ok(resp)
}

/// Carries a session over one WebSocket until it drops, another takes its
/// place or the session ends: what is kept, from the client's next message
/// on, and the client's messages to the bridge, each acknowledged.
async fn carry_wire(session: Arc<Session>, mut ws: WebSocket, carrier: u64, has: u64) {
    let mut codec = Codec::new(session.carry.compress, session.carry.limit + 16);
    let mut inbox = {
        let mut st = session.state();
        if st.carrier != carrier {
            return;
        }
        st.attached = true;
        Inbox::at(st.received)
    };
    let mut next = has + 1;
    let mut changed = session.changed.subscribe();
    let mut keep = KeepAlive::new();
    let mut pending: Option<Message> = None;
    let mut ending: Option<(u16, String)> = None;
    loop {
        changed.borrow_and_update();
        let mut frames = Vec::new();
        let (more, finished) = {
            let st = session.state();
            if st.carrier != carrier {
                // Another carrier has the session: this one leaves it be.
                return;
            }
            let mut sent = 0;
            while next <= st.out.sent() && sent < BATCH {
                let Some(m) = st.out.get(next) else {
                    ending = Some((1002, "acknowledged what it was not sent".into()));
                    break;
                };
                let f = codec.encode(m);
                sent += f.len();
                frames.push(f);
                next += 1;
            }
            (
                next <= st.out.sent(),
                st.done && st.out.acked() == st.out.sent(),
            )
        };
        if ending.is_some() || session.ended.is_cancelled() || finished {
            break;
        }
        if !frames.is_empty() || inbox.due(Instant::now()) {
            // An acknowledgement owed goes with what is sent.
            if inbox.owed() {
                let ack = codec.ack(inbox.ack());
                if ws.feed(WsMessage::Binary(ack.into())).await.is_err() {
                    break;
                }
            }
            let mut failed = false;
            for f in frames {
                if ws.feed(WsMessage::Binary(f.into())).await.is_err() {
                    failed = true;
                    break;
                }
            }
            if failed || ws.flush().await.is_err() {
                break;
            }
        }
        let ack_at = inbox
            .due_at()
            .map(tokio::time::Instant::from_std)
            .unwrap_or_else(|| tokio::time::Instant::now() + PING);
        tokio::select! {
            r = changed.changed() => if r.is_err() { break },
            _ = session.ended.cancelled() => break,
            _ = std::future::ready(()), if more => {}
            msg = ws.recv(), if pending.is_none() => match msg {
                Some(Ok(WsMessage::Binary(b))) => match codec.decode(&b) {
                    Ok(Frame::Ack(n)) => {
                        let ok = session.state().out.ack(n);
                        if !ok {
                            ending = Some((1002, "acknowledged more than was sent".into()));
                            break;
                        }
                        session.changed();
                    }
                    Ok(Frame::Message(m)) => {
                        if m.len() > session.carry.limit {
                            ending = Some((1009, "a message larger than allowed".into()));
                            break;
                        }
                        pending = Some(m);
                    }
                    Err(e) => {
                        ending = Some((1007, e.0));
                        break;
                    }
                },
                Some(Ok(WsMessage::Pong(_))) => keep.pong(),
                Some(Ok(WsMessage::Ping(_))) => {}
                Some(Ok(WsMessage::Text(_))) => {
                    ending = Some((1003, "the wire carries binary messages alone".into()));
                    break;
                }
                Some(Ok(WsMessage::Close(_))) | Some(Err(_)) | None => break,
            },
            permit = session.to_bridge.reserve(), if pending.is_some() => {
                let Ok(permit) = permit else { break };
                let Some(m) = pending.take() else { continue };
                let closing = matches!(m, Message::Close(..));
                let len = m.len();
                {
                    // Counted and handed on together, unless another
                    // carrier has the session, whose client sends it again.
                    let mut st = session.state();
                    if st.carrier != carrier {
                        return;
                    }
                    permit.send(m);
                    st.received += 1;
                }
                inbox.arrived(len, Instant::now());
                if closing {
                    // The client has ended the socket: there is nothing to
                    // take up again.
                    session.ended.cancel();
                }
            }
            _ = tokio::time::sleep_until(ack_at), if inbox.owed() => {}
            alive = keep.due() => {
                if !alive || ws.send(WsMessage::Ping(bytes::Bytes::new())).await.is_err() {
                    break;
                }
            }
        }
    }
    let ended = session.ended.is_cancelled() || session.state().done;
    {
        let mut st = session.state();
        if st.carrier == carrier {
            st.attached = false;
            st.left = Instant::now();
        }
    }
    match ending {
        Some((code, why)) => {
            // A client that breaks the wire cannot take it up again.
            session.ended.cancel();
            close(&mut ws, code, &why).await;
        }
        None if ended => {
            let all_had = {
                let st = session.state();
                st.out.acked() == st.out.sent()
            };
            if all_had {
                session.ended.cancel();
            }
            close(&mut ws, 1000, "").await;
        }
        None => {}
    }
}

/// Carries a socket over a plain WebSocket, each message as it is.
async fn plain(
    mut ws: WebSocket,
    to_bridge: mpsc::Sender<Message>,
    mut from_bridge: mpsc::Receiver<Message>,
    carry: Carry,
) {
    let mut keep = KeepAlive::new();
    let mut pending: Option<Message> = None;
    loop {
        tokio::select! {
            m = from_bridge.recv() => {
                let sent = match m {
                    Some(Message::Binary(b)) => ws.send(WsMessage::Binary(b.into())).await,
                    Some(Message::Text(t)) => ws.send(WsMessage::Text(t.into())).await,
                    Some(Message::Close(code, why)) => {
                        close(&mut ws, code, &why).await;
                        return;
                    }
                    None => {
                        close(&mut ws, 1000, "").await;
                        return;
                    }
                };
                if sent.is_err() {
                    return;
                }
            }
            msg = ws.recv(), if pending.is_none() => match msg {
                Some(Ok(WsMessage::Binary(b))) => pending = Some(Message::Binary(b.to_vec())),
                Some(Ok(WsMessage::Text(t))) => {
                    if carry.answer_pings && t.as_str() == "ping" {
                        if ws.send(WsMessage::Text("pong".into())).await.is_err() {
                            return;
                        }
                    } else {
                        pending = Some(Message::Text(t.to_string()));
                    }
                }
                Some(Ok(WsMessage::Pong(_))) => keep.pong(),
                Some(Ok(WsMessage::Ping(_))) => {}
                Some(Ok(WsMessage::Close(_))) | Some(Err(_)) | None => return,
            },
            permit = to_bridge.reserve(), if pending.is_some() => match (permit, pending.take()) {
                (Ok(p), Some(m)) => p.send(m),
                _ => return,
            },
            alive = keep.due(), if carry.ping => {
                if !alive || ws.send(WsMessage::Ping(bytes::Bytes::new())).await.is_err() {
                    return;
                }
            }
        }
    }
}

async fn close(ws: &mut WebSocket, code: u16, reason: &str) {
    let _ = ws
        .send(WsMessage::Close(Some(CloseFrame {
            code,
            reason: reason.into(),
        })))
        .await;
}

/// Pings a socket every PING, ending it when a pong did not come back in
/// time: due says whether the socket is alive.
struct KeepAlive {
    tick: tokio::time::Interval,
    waiting: bool,
}

impl KeepAlive {
    fn new() -> KeepAlive {
        let mut tick = tokio::time::interval(PING);
        tick.reset();
        KeepAlive {
            tick,
            waiting: false,
        }
    }

    /// Waits for the next ping, and says whether the socket is alive.
    async fn due(&mut self) -> bool {
        self.tick.tick().await;
        !std::mem::replace(&mut self.waiting, true)
    }

    fn pong(&mut self) {
        self.waiting = false;
    }
}
