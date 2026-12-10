//! What the app's connections to each environment have carried since it
//! started: bytes each way on the network (TLS and all) and as the
//! messages were before compression, sockets opened, dropped and taken up
//! again, paused, and the last drop's reason. The sockets count (ws.rs, the event
//! stream in api.rs); the status bar's connection details read them.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

/// What a connection is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    Terminal,
    Code,
    Desktop,
    /// The place's event stream, which every environment there shares.
    Events,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::Terminal, Kind::Code, Kind::Desktop, Kind::Events];

    pub fn label(self) -> &'static str {
        match self {
            Kind::Terminal => "Terminals",
            Kind::Code => "Code service",
            Kind::Desktop => "Desktop",
            Kind::Events => "Environment list",
        }
    }
}

/// One kind of connection to one environment, counted.
#[derive(Debug, Default)]
pub struct Meter {
    sent: AtomicU64,
    received: AtomicU64,
    sent_plain: AtomicU64,
    received_plain: AtomicU64,
    opened: AtomicU64,
    resumed: AtomicU64,
    dropped: AtomicU64,
    open: AtomicI64,
    paused: AtomicI64,
    wire: AtomicBool,
    last_drop: Mutex<Option<(SystemTime, String)>>,
}

impl Meter {
    pub fn sent(&self, n: usize) {
        self.sent.fetch_add(n as u64, Ordering::Relaxed);
    }

    pub fn received(&self, n: usize) {
        self.received.fetch_add(n as u64, Ordering::Relaxed);
    }

    /// A message's bytes as they were before compression.
    pub fn sent_plain(&self, n: usize) {
        self.sent_plain.fetch_add(n as u64, Ordering::Relaxed);
    }

    pub fn received_plain(&self, n: usize) {
        self.received_plain.fetch_add(n as u64, Ordering::Relaxed);
    }

    /// A socket opened afresh, over Hangar's wire or not.
    pub fn opened(&self, wire: bool) {
        self.opened.fetch_add(1, Ordering::Relaxed);
        self.open.fetch_add(1, Ordering::Relaxed);
        self.wire.store(wire, Ordering::Relaxed);
    }

    /// A socket taken up again where it left off.
    pub fn resumed(&self) {
        self.resumed.fetch_add(1, Ordering::Relaxed);
        self.open.fetch_add(1, Ordering::Relaxed);
    }

    /// A socket lost, and why.
    pub fn dropped(&self, why: &str) {
        self.dropped.fetch_add(1, Ordering::Relaxed);
        self.open.fetch_sub(1, Ordering::Relaxed);
        *self.last_drop.lock().unwrap() = Some((SystemTime::now(), why.to_string()));
    }

    /// A socket closed here, as it was meant to be.
    pub fn closed(&self) {
        self.open.fetch_sub(1, Ordering::Relaxed);
    }

    /// A connection paused, or carrying on, for Low Data Mode: a terminal
    /// out of sight with its socket closed, the desktop sent no frames.
    pub fn paused(&self, paused: bool) {
        self.paused
            .fetch_add(if paused { 1 } else { -1 }, Ordering::Relaxed);
    }

    pub fn read(&self) -> Counts {
        let get = |a: &AtomicU64| a.load(Ordering::Relaxed);
        Counts {
            sent: get(&self.sent),
            received: get(&self.received),
            sent_plain: get(&self.sent_plain),
            received_plain: get(&self.received_plain),
            opened: get(&self.opened),
            resumed: get(&self.resumed),
            dropped: get(&self.dropped),
            open: self.open.load(Ordering::Relaxed).max(0) as u64,
            paused: self.paused.load(Ordering::Relaxed).max(0) as u64,
            wire: self.wire.load(Ordering::Relaxed),
            last_drop: self.last_drop.lock().unwrap().clone(),
        }
    }
}

/// A meter's counts at a moment.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Counts {
    /// Bytes on the network, each way.
    pub sent: u64,
    pub received: u64,
    /// The messages' bytes before compression, each way.
    pub sent_plain: u64,
    pub received_plain: u64,
    /// Sockets opened afresh, taken up again, and lost.
    pub opened: u64,
    pub resumed: u64,
    pub dropped: u64,
    /// Sockets up at the moment the counts were read.
    pub open: u64,
    /// Connections paused at that moment.
    pub paused: u64,
    /// Whether the last socket opened speaks Hangar's wire.
    pub wire: bool,
    pub last_drop: Option<(SystemTime, String)>,
}

impl Counts {
    /// Another's counts added to these: the last drop the later of the two.
    pub fn add(&mut self, o: &Counts) {
        self.sent += o.sent;
        self.received += o.received;
        self.sent_plain += o.sent_plain;
        self.received_plain += o.received_plain;
        self.opened += o.opened;
        self.resumed += o.resumed;
        self.dropped += o.dropped;
        self.open += o.open;
        self.paused += o.paused;
        self.wire |= o.wire;
        if o.last_drop.as_ref().map(|d| d.0) > self.last_drop.as_ref().map(|d| d.0) {
            self.last_drop = o.last_drop.clone();
        }
    }
}

type Key = (String, String, Kind);

fn meters() -> &'static Mutex<HashMap<Key, Arc<Meter>>> {
    static METERS: OnceLock<Mutex<HashMap<Key, Arc<Meter>>>> = OnceLock::new();
    METERS.get_or_init(Default::default)
}

/// The meter of a kind of connection to an environment of a place (by its
/// ID, `store::place_id`); the event stream's environment is empty.
pub fn meter(place: &str, env: &str, kind: Kind) -> Arc<Meter> {
    meters()
        .lock()
        .unwrap()
        .entry((place.to_string(), env.to_string(), kind))
        .or_default()
        .clone()
}

/// The meter a socket to url counts into, from its path: the client API's
/// `/environments/{id}/terminal`, `/code` or `/desktop`.
pub fn meter_for(url: &str) -> Option<Arc<Meter>> {
    let place = crate::store::place_id(url);
    let path = url.split_once("/api/v1/environments/")?.1;
    let path = path.split('?').next().unwrap_or(path);
    let mut parts = path.split('/');
    let env = parts.next().filter(|e| !e.is_empty())?;
    let kind = match parts.next()? {
        "terminal" => Kind::Terminal,
        "code" => Kind::Code,
        "desktop" => Kind::Desktop,
        _ => return None,
    };
    Some(meter(&place, env, kind))
}

/// An environment's connections counted, by kind, the place's event stream
/// among them.
pub fn environment(place: &str, env: &str) -> Vec<(Kind, Counts)> {
    let meters = meters().lock().unwrap();
    Kind::ALL
        .iter()
        .map(|&k| {
            let env = if k == Kind::Events { "" } else { env };
            let counts = meters
                .get(&(place.to_string(), env.to_string(), k))
                .map(|m| m.read())
                .unwrap_or_default();
            (k, counts)
        })
        .collect()
}

/// A TCP stream counting what it carries into a meter.
pub struct Counted {
    pub tcp: TcpStream,
    meter: Option<Arc<Meter>>,
}

impl Counted {
    pub fn new(tcp: TcpStream, meter: Option<Arc<Meter>>) -> Counted {
        Counted { tcp, meter }
    }
}

impl Read for Counted {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.tcp.read(buf)?;
        if let Some(m) = &self.meter {
            m.received(n);
        }
        Ok(n)
    }
}

impl Write for Counted {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.tcp.write(buf)?;
        if let Some(m) = &self.meter {
            m.sent(n);
        }
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.tcp.flush()
    }
}
