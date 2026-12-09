//! badnet: a TCP proxy that imitates a bad mobile link, a train's, between
//! the desktop app and the dev stack, and counts the bytes each connection
//! carries.
//!
//! Each direction of a connection is delayed by `--latency` plus up to
//! `--jitter`, in order. `--rate` is one link's bandwidth, which every
//! connection shares. A blackout holds everything until it ends, as TCP's
//! retransmission would, and may end by resetting every connection, as a
//! change of cell does. A new connection reaches the server a handshake's
//! round trip after the client connects.
//!
//! Against the dev stack, whose Caddy on 127.0.0.1:8080 answers any host,
//! from `crates/`:
//!
//! ```text
//! cargo run -p hangar-wire --example badnet -- --latency 150 --jitter 600 --blackout-every 90 --blackout-for 20
//! ```
//!
//! then add a place at `http://hangar.localhost:18088` in the app.
//!
//! Commands on stdin, one a line: `b SECS` begins a blackout of SECS, `r`
//! resets every connection, `s` prints stats, `z` zeroes the counters, `q`
//! quits. `--help` lists the options.

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::io::{self, Write as _};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::{ReadHalf, WriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, mpsc, watch};
use tokio::time::{Instant, sleep, sleep_until};

const USAGE: &str = "\
usage: badnet [options]

  --listen ADDR          where the app connects (127.0.0.1:18088)
  --to ADDR              the server (127.0.0.1:8080)
  --latency MS           delay each way (0)
  --jitter MS            further random delay each way, up to MS (0)
  --rate BYTES_PER_SEC   one link's bandwidth each way, shared by every
                         connection; k is 1000, m 1000000 (unlimited)
  --blackout-every SECS  service between blackouts, varied by 30%
  --blackout-for SECS    a blackout's length, varied by 30%
  --reset-chance P       chance, 0 to 1, that a blackout ends by resetting
                         every connection (0)
  --json                 print JSON lines

commands on stdin, one a line:
  b SECS   a blackout of SECS, starting at once
  r        reset every connection
  s        open connections, totals by request, and the total
  z        zero the counters
  q        quit
";

/// Bytes of one direction read and not yet delivered: what a TCP sender
/// has in flight. A full window stops the reading, which holds the sender
/// back.
const WINDOW: usize = 2 << 20;
/// The largest read. With `--rate` a read is a twentieth of a second's
/// worth, from 1 KiB up to this.
const READ: usize = 16 << 10;
/// The most of a request read to find its first line.
const HEAD_MAX: usize = 4096;
/// A label longer than this loses its query's values, then its tail.
const LABEL_MAX: usize = 100;
const TOTAL_EVERY: Duration = Duration::from_secs(10);
/// The group of a connection whose client has sent nothing.
const NO_DATA: &str = "(no data)";

struct Opts {
    listen: String,
    to: String,
    latency: Duration,
    jitter: Duration,
    rate: Option<f64>,
    /// Seconds of service between blackouts, and a blackout's length.
    blackouts: Option<(f64, f64)>,
    reset_chance: f64,
    json: bool,
}

fn parse(mut args: impl Iterator<Item = String>) -> Result<Opts, String> {
    let mut o = Opts {
        listen: "127.0.0.1:18088".into(),
        to: "127.0.0.1:8080".into(),
        latency: Duration::ZERO,
        jitter: Duration::ZERO,
        rate: None,
        blackouts: None,
        reset_chance: 0.0,
        json: false,
    };
    let (mut every, mut length) = (None, None);
    while let Some(arg) = args.next() {
        let (name, inline) = match arg.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n.to_string(), Some(v.to_string())),
            _ => (arg, None),
        };
        let mut value = || {
            inline
                .clone()
                .or_else(|| args.next())
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match name.as_str() {
            "-h" | "--help" => {
                print!("{USAGE}");
                std::process::exit(0);
            }
            "--json" => o.json = true,
            "--listen" => o.listen = value()?,
            "--to" => o.to = value()?,
            "--latency" => o.latency = millis(&value()?)?,
            "--jitter" => o.jitter = millis(&value()?)?,
            "--rate" => o.rate = Some(rate(&value()?)?),
            "--blackout-every" => every = Some(seconds(&value()?)?),
            "--blackout-for" => length = Some(seconds(&value()?)?),
            "--reset-chance" => {
                let v = value()?;
                o.reset_chance = v
                    .parse()
                    .ok()
                    .filter(|p: &f64| (0.0..=1.0).contains(p))
                    .ok_or_else(|| format!("--reset-chance {v}: not a number from 0 to 1"))?;
            }
            _ => return Err(format!("unknown option {name}")),
        }
    }
    o.blackouts = match (every, length) {
        (Some(e), Some(l)) => Some((e, l)),
        (None, None) => None,
        _ => return Err("--blackout-every and --blackout-for go together".into()),
    };
    Ok(o)
}

fn number(s: &str) -> Option<f64> {
    s.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0)
}

fn millis(s: &str) -> Result<Duration, String> {
    number(s)
        .map(|ms| Duration::from_secs_f64(ms / 1000.0))
        .ok_or_else(|| format!("{s}: not a number of milliseconds"))
}

fn seconds(s: &str) -> Result<f64, String> {
    number(s)
        .filter(|v| *v > 0.0)
        .ok_or_else(|| format!("{s}: not a number of seconds"))
}

fn rate(s: &str) -> Result<f64, String> {
    let (digits, scale) = match s.as_bytes().last() {
        Some(b'k' | b'K') => (&s[..s.len() - 1], 1e3),
        Some(b'm' | b'M') => (&s[..s.len() - 1], 1e6),
        _ => (s, 1.0),
    };
    number(digits)
        .map(|v| v * scale)
        .filter(|v| *v >= 1.0)
        .ok_or_else(|| format!("{s}: not a rate in bytes a second"))
}

static RNG: Mutex<u64> = Mutex::new(0x9e37_79b9_7f4a_7c15);

fn seed() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    *RNG.lock().unwrap_or_else(PoisonError::into_inner) ^= nanos | 1;
}

/// A number in [0, 1) from a xorshift64 generator, enough for delays and
/// dice.
fn rand() -> f64 {
    let mut s = RNG.lock().unwrap_or_else(PoisonError::into_inner);
    let mut x = *s;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *s = x;
    (x >> 11) as f64 / (1u64 << 53) as f64
}

/// `secs` varied by up to 30% either way.
fn vary(secs: f64) -> Duration {
    Duration::from_secs_f64(secs * (0.7 + 0.6 * rand()))
}

/// What every connection watches: whether the link is down, and how many
/// times every connection has been reset. A connection belongs to the
/// count it started under, and ends when the count moves on.
#[derive(Clone, Copy, Default)]
struct Link {
    down: bool,
    resets: u64,
}

/// A token bucket shared by every connection in one direction. Tokens may
/// go below zero: a caller waits until its debt is paid, so callers pass
/// in the order they asked, at the bucket's rate.
struct Bucket {
    rate: f64,
    burst: f64,
    state: Mutex<(f64, Instant)>,
}

impl Bucket {
    fn new(rate: f64) -> Self {
        let burst = (rate / 20.0).max(1500.0);
        Self {
            rate,
            burst,
            state: Mutex::new((burst, Instant::now())),
        }
    }

    async fn take(&self, n: usize) {
        let wait = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let (tokens, at) = &mut *state;
            let now = Instant::now();
            *tokens = (*tokens + now.duration_since(*at).as_secs_f64() * self.rate).min(self.burst)
                - n as f64;
            *at = now;
            if *tokens < 0.0 {
                Duration::from_secs_f64(-*tokens / self.rate)
            } else {
                Duration::ZERO
            }
        };
        sleep(wait).await;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dir {
    /// Client to server.
    Up,
    /// Server to client.
    Down,
}

impl Dir {
    fn closed(self) -> Ended {
        match self {
            Dir::Up => Ended::ClientClosed,
            Dir::Down => Ended::ServerClosed,
        }
    }

    /// Up reads from the client and writes to the server; down the other
    /// way round.
    fn read_failed(self, e: io::Error) -> Ended {
        match self {
            Dir::Up => Ended::client(e),
            Dir::Down => Ended::server(e),
        }
    }

    fn write_failed(self, e: io::Error) -> Ended {
        match self {
            Dir::Up => Ended::server(e),
            Dir::Down => Ended::client(e),
        }
    }
}

/// How a connection ended.
enum Ended {
    ClientClosed,
    ServerClosed,
    ClientReset,
    ServerReset,
    ClientError(String),
    ServerError(String),
    ConnectFailed(String),
    /// Reset by badnet, by `r` or at the end of a blackout.
    Reset,
}

impl Ended {
    fn client(e: io::Error) -> Self {
        if e.kind() == io::ErrorKind::ConnectionReset {
            Self::ClientReset
        } else {
            Self::ClientError(e.to_string())
        }
    }

    fn server(e: io::Error) -> Self {
        if e.kind() == io::ErrorKind::ConnectionReset {
            Self::ServerReset
        } else {
            Self::ServerError(e.to_string())
        }
    }

    /// Whether both sides closed in order. Any other end resets both.
    fn clean(&self) -> bool {
        matches!(self, Self::ClientClosed | Self::ServerClosed)
    }
}

impl fmt::Display for Ended {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ClientClosed => f.write_str("closed by client"),
            Self::ServerClosed => f.write_str("closed by server"),
            Self::ClientReset => f.write_str("reset by client"),
            Self::ServerReset => f.write_str("reset by server"),
            Self::ClientError(e) => write!(f, "client error: {e}"),
            Self::ServerError(e) => write!(f, "server error: {e}"),
            Self::ConnectFailed(e) => write!(f, "connect failed: {e}"),
            Self::Reset => f.write_str("reset by badnet"),
        }
    }
}

struct Conn {
    label: Option<String>,
    group: Option<String>,
    up: u64,
    down: u64,
    opened: Instant,
}

#[derive(Clone, Copy, Default)]
struct Group {
    conns: u64,
    up: u64,
    down: u64,
}

/// Counters since the start or the last `z`.
#[derive(Default)]
struct Stats {
    open: BTreeMap<u64, Conn>,
    /// Closed connections, by group.
    closed: BTreeMap<String, Group>,
    up: u64,
    down: u64,
    /// Whether anything moved since the last periodic total.
    changed: bool,
}

/// A field of a JSON line.
enum V<'a> {
    S(&'a str),
    U(u64),
    F(f64),
    B(bool),
    Null,
}

struct Shared {
    opts: Opts,
    start: Instant,
    stats: Mutex<Stats>,
    link: watch::Sender<Link>,
    /// Up's and down's.
    buckets: [Option<Bucket>; 2],
    read_size: usize,
    next_id: AtomicU64,
}

impl Shared {
    fn delay(&self) -> Duration {
        self.opts.latency + self.opts.jitter.mul_f64(rand())
    }

    fn stats(&self) -> MutexGuard<'_, Stats> {
        self.stats.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// One line of output, stamped with the seconds since the start: `text`,
    /// or with `--json` the event and its fields.
    fn line(&self, event: &str, text: &str, fields: &[(&str, V<'_>)]) -> String {
        let t = self.start.elapsed().as_secs_f64();
        if !self.opts.json {
            return format!("{t:9.3}  {text}");
        }
        let mut s = format!("{{\"t\":{t:.3},\"event\":\"{event}\"");
        for (k, v) in fields {
            let _ = write!(s, ",\"{k}\":");
            match v {
                V::S(x) => quote(&mut s, x),
                V::U(x) => {
                    let _ = write!(s, "{x}");
                }
                V::F(x) => {
                    let _ = write!(s, "{x:.3}");
                }
                V::B(x) => {
                    let _ = write!(s, "{x}");
                }
                V::Null => s.push_str("null"),
            }
        }
        s.push('}');
        s
    }

    fn print(&self, lines: &[String]) {
        let mut out = io::stdout().lock();
        for l in lines {
            let _ = writeln!(out, "{l}");
        }
        let _ = out.flush();
    }

    fn event(&self, event: &str, text: &str, fields: &[(&str, V<'_>)]) {
        self.print(&[self.line(event, text, fields)]);
    }

    fn conn_line(&self, event: &str, id: u64, c: &Conn, end: Option<&Ended>) -> String {
        let secs = c.opened.elapsed().as_secs_f64();
        let label = c.label.as_deref();
        let end = end.map(ToString::to_string);
        let text = format!(
            "{event:<5} #{id:<4} up {:>10}  down {:>10}  {secs:7.1} s  {}{}",
            human(c.up),
            human(c.down),
            end.as_deref().map_or(String::new(), |e| format!("{e}  ")),
            label.unwrap_or("-"),
        );
        let mut fields = vec![
            ("id", V::U(id)),
            ("label", label.map_or(V::Null, V::S)),
            ("up", V::U(c.up)),
            ("down", V::U(c.down)),
            ("secs", V::F(secs)),
        ];
        if let Some(e) = &end {
            fields.push(("end", V::S(e)));
        }
        self.line(event, &text, &fields)
    }

    fn total(&self, st: &Stats) -> String {
        let open = st.open.len() as u64;
        self.line(
            "total",
            &format!(
                "total up {}  down {}  open {open}",
                human(st.up),
                human(st.down)
            ),
            &[
                ("up", V::U(st.up)),
                ("down", V::U(st.down)),
                ("open", V::U(open)),
            ],
        )
    }

    fn started(&self) {
        let o = &self.opts;
        let rate = o.rate.map_or("unlimited".into(), |r| format!("{r:.0} B/s"));
        let blackouts = o.blackouts.map_or("none".into(), |(every, length)| {
            format!("of ~{length} s after ~{every} s up")
        });
        let text = format!(
            "listening on {}, forwarding to {}; latency {} ms + up to {} ms each way, \
             rate {rate}, blackouts {blackouts}, reset chance {}",
            o.listen,
            o.to,
            o.latency.as_millis(),
            o.jitter.as_millis(),
            o.reset_chance,
        );
        let (every, length) = o
            .blackouts
            .map_or((V::Null, V::Null), |(e, l)| (V::F(e), V::F(l)));
        self.event(
            "listening",
            &text,
            &[
                ("listen", V::S(&o.listen)),
                ("to", V::S(&o.to)),
                ("latency_ms", V::F(o.latency.as_secs_f64() * 1000.0)),
                ("jitter_ms", V::F(o.jitter.as_secs_f64() * 1000.0)),
                ("rate", o.rate.map_or(V::Null, V::F)),
                ("blackout_every", every),
                ("blackout_for", length),
                ("reset_chance", V::F(o.reset_chance)),
            ],
        );
    }

    fn opened(&self, id: u64) {
        let mut st = self.stats();
        st.open.insert(
            id,
            Conn {
                label: None,
                group: None,
                up: 0,
                down: 0,
                opened: Instant::now(),
            },
        );
        st.changed = true;
    }

    fn set_label(&self, id: u64, label: String, group: String) {
        if let Some(c) = self.stats().open.get_mut(&id) {
            c.label = Some(label);
            c.group = Some(group);
        }
    }

    fn count(&self, id: u64, dir: Dir, n: usize) {
        let n = n as u64;
        let mut st = self.stats();
        match dir {
            Dir::Up => st.up += n,
            Dir::Down => st.down += n,
        }
        if let Some(c) = st.open.get_mut(&id) {
            match dir {
                Dir::Up => c.up += n,
                Dir::Down => c.down += n,
            }
        }
        st.changed = true;
    }

    fn closed(&self, id: u64, ended: &Ended) {
        let mut st = self.stats();
        let Some(c) = st.open.remove(&id) else {
            return;
        };
        let g = st
            .closed
            .entry(c.group.clone().unwrap_or_else(|| NO_DATA.into()))
            .or_default();
        g.conns += 1;
        g.up += c.up;
        g.down += c.down;
        st.changed = true;
        drop(st);
        self.print(&[self.conn_line("close", id, &c, Some(ended))]);
    }

    /// `s`: every open connection, the totals by group, closed connections'
    /// and open ones' together, most bytes first, and the total.
    fn report(&self) {
        let st = self.stats();
        let mut lines: Vec<String> = st
            .open
            .iter()
            .map(|(id, c)| self.conn_line("open", *id, c, None))
            .collect();
        let mut groups = st.closed.clone();
        for c in st.open.values() {
            let g = groups
                .entry(c.group.clone().unwrap_or_else(|| NO_DATA.into()))
                .or_default();
            g.conns += 1;
            g.up += c.up;
            g.down += c.down;
        }
        let mut groups: Vec<(String, Group)> = groups.into_iter().collect();
        groups.sort_by_key(|(_, g)| std::cmp::Reverse(g.up + g.down));
        for (name, g) in &groups {
            let text = format!(
                "group x{:<4} up {:>10}  down {:>10}  {name}",
                g.conns,
                human(g.up),
                human(g.down)
            );
            lines.push(self.line(
                "group",
                &text,
                &[
                    ("group", V::S(name)),
                    ("conns", V::U(g.conns)),
                    ("up", V::U(g.up)),
                    ("down", V::U(g.down)),
                ],
            ));
        }
        lines.push(self.total(&st));
        drop(st);
        self.print(&lines);
    }

    /// The periodic total, when anything moved since the last.
    fn tick(&self) {
        let mut st = self.stats();
        if !st.changed {
            return;
        }
        st.changed = false;
        let line = self.total(&st);
        drop(st);
        self.print(&[line]);
    }

    fn zero(&self) {
        let mut st = self.stats();
        st.up = 0;
        st.down = 0;
        st.closed.clear();
        for c in st.open.values_mut() {
            c.up = 0;
            c.down = 0;
        }
        st.changed = true;
        drop(st);
        self.event("zero", "zeroed the counters", &[]);
    }

    fn reset_all(&self) {
        let n = self.stats().open.len() as u64;
        self.link.send_modify(|l| l.resets += 1);
        self.event(
            "reset",
            &format!("reset {}", connections(n)),
            &[("connections", V::U(n))],
        );
    }

    fn quit(&self) -> ! {
        let st = self.stats();
        let line = self.total(&st);
        drop(st);
        self.print(&[line]);
        std::process::exit(0)
    }
}

fn note(msg: &str) {
    eprintln!("badnet: {msg}");
}

fn quote(s: &mut String, x: &str) {
    s.push('"');
    for c in x.chars() {
        match c {
            '"' => s.push_str("\\\""),
            '\\' => s.push_str("\\\\"),
            c if (c as u32) < 0x20 => {
                let _ = write!(s, "\\u{:04x}", c as u32);
            }
            c => s.push(c),
        }
    }
    s.push('"');
}

fn connections(n: u64) -> String {
    if n == 1 {
        "1 connection".into()
    } else {
        format!("{n} connections")
    }
}

fn human(n: u64) -> String {
    const K: f64 = 1024.0;
    let f = n as f64;
    if n < 1024 {
        format!("{n} B")
    } else if f < K * K {
        format!("{:.1} KiB", f / K)
    } else if f < K * K * K {
        format!("{:.1} MiB", f / K / K)
    } else {
        format!("{:.2} GiB", f / K / K / K)
    }
}

/// A connection's label, the first line the client sent, and its group:
/// the method and path, with no query and with IDs as `{id}`.
fn label(head: &[u8]) -> (String, String) {
    let line = head.split(|&b| b == b'\n').next().unwrap_or_default();
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    let line: String = line
        .iter()
        .map(|&b| {
            if (0x20..0x7f).contains(&b) {
                b as char
            } else {
                '.'
            }
        })
        .collect();
    (shorten(&line), group(&line))
}

fn shorten(line: &str) -> String {
    if line.len() <= LABEL_MAX {
        return line.to_string();
    }
    let mut words = line.splitn(3, ' ');
    let mut s = match (words.next(), words.next()) {
        (Some(method), Some(target)) => match target.split_once('?') {
            Some((path, query)) => {
                let mut s = format!("{method} {path}?");
                for (i, pair) in query.split('&').enumerate() {
                    if i > 0 {
                        s.push('&');
                    }
                    s.push_str(pair.split('=').next().unwrap_or(pair));
                    s.push_str("=…");
                }
                if let Some(rest) = words.next() {
                    s.push(' ');
                    s.push_str(rest);
                }
                s
            }
            None => line.to_string(),
        },
        _ => line.to_string(),
    };
    if s.chars().count() > LABEL_MAX {
        s = s.chars().take(LABEL_MAX - 1).collect();
        s.push('…');
    }
    s
}

fn group(line: &str) -> String {
    let mut words = line.split(' ');
    match (words.next(), words.next()) {
        (Some(method), Some(target)) if target.starts_with('/') => {
            let path = target.split(['?', '#']).next().unwrap_or(target);
            let path: Vec<&str> = path
                .split('/')
                .map(|seg| if is_id(seg) { "{id}" } else { seg })
                .collect();
            format!("{method} {}", path.join("/"))
        }
        _ => "(other)".into(),
    }
}

/// Whether a path segment looks like an ID: a UUID, a number, a run of hex
/// with a digit in it, or a long token with a digit in it.
fn is_id(seg: &str) -> bool {
    let b = seg.as_bytes();
    let digit = b.iter().any(u8::is_ascii_digit);
    let uuid = b.len() == 36
        && b.iter().enumerate().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                *c == b'-'
            } else {
                c.is_ascii_hexdigit()
            }
        });
    uuid || (!b.is_empty() && b.iter().all(u8::is_ascii_digit))
        || (b.len() >= 8 && digit && b.iter().all(u8::is_ascii_hexdigit))
        || (b.len() >= 16
            && digit
            && b.iter()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.' | b'%')))
}

/// Waits until the link is up, failing once the connection's resets have
/// moved on.
async fn link_up(link: &mut watch::Receiver<Link>, generation: u64) -> Result<(), Ended> {
    loop {
        let l = *link.borrow_and_update();
        if l.resets != generation {
            return Err(Ended::Reset);
        }
        if !l.down {
            return Ok(());
        }
        if link.changed().await.is_err() {
            return Ok(());
        }
    }
}

/// Returns once the connection's resets have moved on.
async fn reset_seen(mut link: watch::Receiver<Link>, generation: u64) {
    loop {
        if link.borrow_and_update().resets != generation {
            return;
        }
        if link.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// Labels a connection from what its client sent before the server was
/// reached, so one waiting out a blackout, or never reaching the server, has
/// its label too.
async fn peek_label(sh: &Shared, id: u64, client: &TcpStream) {
    let mut buf = vec![0; HEAD_MAX];
    if let Ok(n) = client.peek(&mut buf).await
        && buf[..n].contains(&b'\n')
    {
        let (label, group) = label(&buf[..n]);
        sh.set_label(id, label, group);
    }
}

async fn serve(sh: Arc<Shared>, mut client: TcpStream) {
    let id = sh.next_id.fetch_add(1, Ordering::Relaxed);
    let link = sh.link.subscribe();
    let generation = link.borrow().resets;
    let _ = client.set_nodelay(true);
    sh.opened(id);
    let server = {
        let connecting = connect(&sh, generation);
        let reset = reset_seen(link.clone(), generation);
        let peek = peek_label(&sh, id, &client);
        tokio::pin!(connecting, reset, peek);
        let mut peeking = true;
        loop {
            tokio::select! {
                r = &mut connecting => break r,
                () = &mut reset => break Err(Ended::Reset),
                () = &mut peek, if peeking => peeking = false,
            }
        }
    };
    let ended = match server {
        Ok(mut server) => {
            let ended = tokio::select! {
                e = run(&sh, id, generation, &mut client, &mut server) => e,
                () = reset_seen(link.clone(), generation) => Ended::Reset,
            };
            if !ended.clean() {
                let _ = server.set_zero_linger();
            }
            ended
        }
        Err(e) => e,
    };
    if !ended.clean() {
        let _ = client.set_zero_linger();
    }
    drop(client);
    sh.closed(id, &ended);
}

/// Connects to the server a handshake's round trip after the client
/// connected, once the link is up.
async fn connect(sh: &Shared, generation: u64) -> Result<TcpStream, Ended> {
    let mut link = sh.link.subscribe();
    sleep(sh.delay() + sh.delay()).await;
    link_up(&mut link, generation).await?;
    let server = TcpStream::connect(&sh.opts.to)
        .await
        .map_err(|e| Ended::ConnectFailed(e.to_string()))?;
    let _ = server.set_nodelay(true);
    Ok(server)
}

/// Carries both directions until both have closed, or one fails. A
/// reset wins over a close, and the first close over a failure after it.
async fn run(
    sh: &Shared,
    id: u64,
    generation: u64,
    client: &mut TcpStream,
    server: &mut TcpStream,
) -> Ended {
    let first = OnceLock::new();
    let (client_read, client_write) = client.split();
    let (server_read, server_write) = server.split();
    let up = Pipe {
        sh,
        id,
        generation,
        dir: Dir::Up,
        first: &first,
    };
    let down = Pipe {
        dir: Dir::Down,
        ..up
    };
    let result = tokio::try_join!(
        up.run(client_read, server_write),
        down.run(server_read, client_write)
    );
    match result {
        Ok(_) => first.into_inner().unwrap_or(Ended::ClientClosed),
        Err(Ended::Reset) => Ended::Reset,
        Err(e) => first.into_inner().unwrap_or(e),
    }
}

/// One direction of a connection.
#[derive(Clone, Copy)]
struct Pipe<'a> {
    sh: &'a Shared,
    id: u64,
    generation: u64,
    dir: Dir,
    /// The first side to close.
    first: &'a OnceLock<Ended>,
}

impl Pipe<'_> {
    /// Reads chunks as they come, each due a delay after it was read and no
    /// earlier than the one before, and writes each when it is due, the
    /// link is up and the bucket allows. The end of the stream follows the
    /// last chunk as a shutdown.
    async fn run(self, mut from: ReadHalf<'_>, mut to: WriteHalf<'_>) -> Result<(), Ended> {
        let window = Semaphore::new(WINDOW);
        let (tx, mut rx) = mpsc::unbounded_channel::<(Instant, Option<Vec<u8>>)>();
        let read = async {
            let mut due = Instant::now();
            let mut head = Vec::new();
            let mut labelled = self.dir == Dir::Down;
            let mut buf = vec![0; self.sh.read_size];
            loop {
                let n = from
                    .read(&mut buf)
                    .await
                    .map_err(|e| self.dir.read_failed(e))?;
                if !labelled {
                    head.extend_from_slice(&buf[..n.min(HEAD_MAX - head.len())]);
                    if n == 0 || head.contains(&b'\n') || head.len() >= HEAD_MAX {
                        labelled = true;
                        if !head.is_empty() {
                            let (label, group) = label(&head);
                            self.sh.set_label(self.id, label, group);
                        }
                    }
                }
                if n == 0 {
                    let _ = self.first.set(self.dir.closed());
                    let _ = tx.send((due.max(Instant::now() + self.sh.delay()), None));
                    return Ok::<(), Ended>(());
                }
                window
                    .acquire_many(n as u32)
                    .await
                    .map_err(|_| Ended::Reset)?
                    .forget();
                due = due.max(Instant::now() + self.sh.delay());
                // A chunk of its own size: a blackout may hold many small ones.
                let _ = tx.send((due, Some(buf[..n].to_vec())));
            }
        };
        let write = async {
            let mut link = self.sh.link.subscribe();
            let bucket = self.sh.buckets[self.dir as usize].as_ref();
            while let Some((due, data)) = rx.recv().await {
                sleep_until(due).await;
                link_up(&mut link, self.generation).await?;
                let Some(data) = data else {
                    let _ = to.shutdown().await;
                    break;
                };
                if let Some(bucket) = bucket {
                    bucket.take(data.len()).await;
                    link_up(&mut link, self.generation).await?;
                }
                to.write_all(&data)
                    .await
                    .map_err(|e| self.dir.write_failed(e))?;
                self.sh.count(self.id, self.dir, data.len());
                window.add_permits(data.len());
            }
            Ok::<(), Ended>(())
        };
        tokio::try_join!(read, write)?;
        Ok(())
    }
}

/// Runs the blackouts: periodic ones with `--blackout-every`, and those
/// `b` asks for, which extend one under way.
async fn blackouts(sh: Arc<Shared>, mut asked: mpsc::UnboundedReceiver<f64>) {
    let mut listening = true;
    let mut next = sh
        .opts
        .blackouts
        .map(|(every, _)| Instant::now() + vary(every));
    // When the current blackout began and when it ends.
    let mut down: Option<(Instant, Instant)> = None;
    loop {
        let wake = down.map(|(_, end)| end).or(next);
        tokio::select! {
            secs = asked.recv(), if listening => match secs {
                Some(secs) => begin(&sh, &mut down, Duration::from_secs_f64(secs)),
                None => listening = false,
            },
            () = sleep_until_some(wake) => {
                let now = Instant::now();
                if let Some((began, end)) = down {
                    if now >= end {
                        finish(&sh, began);
                        down = None;
                        next = sh.opts.blackouts.map(|(every, _)| now + vary(every));
                    }
                } else if let (Some(at), Some((_, length))) = (next, sh.opts.blackouts)
                    && now >= at
                {
                    next = None;
                    begin(&sh, &mut down, vary(length));
                }
            }
        }
    }
}

async fn sleep_until_some(at: Option<Instant>) {
    match at {
        Some(at) => sleep_until(at).await,
        None => std::future::pending().await,
    }
}

fn begin(sh: &Shared, down: &mut Option<(Instant, Instant)>, length: Duration) {
    let now = Instant::now();
    if let Some((_, end)) = down {
        *end = (*end).max(now + length);
        let left = end.duration_since(now).as_secs_f64();
        sh.event(
            "blackout",
            &format!("blackout extended, {left:.1} s left"),
            &[("secs", V::F(left))],
        );
        return;
    }
    *down = Some((now, now + length));
    sh.link.send_modify(|l| l.down = true);
    let secs = length.as_secs_f64();
    sh.event(
        "blackout",
        &format!("blackout for {secs:.1} s"),
        &[("secs", V::F(secs))],
    );
}

/// Ends a blackout, resetting every connection with `--reset-chance`. The
/// link comes up and the resets move on in one change, so no connection
/// due to be reset sends anything first.
fn finish(sh: &Shared, began: Instant) {
    let secs = began.elapsed().as_secs_f64();
    let reset = rand() < sh.opts.reset_chance;
    let n = if reset {
        sh.stats().open.len() as u64
    } else {
        0
    };
    sh.link.send_modify(|l| {
        l.down = false;
        if reset {
            l.resets += 1;
        }
    });
    let text = if reset {
        format!("blackout over after {secs:.1} s, reset {}", connections(n))
    } else {
        format!("blackout over after {secs:.1} s")
    };
    sh.event(
        "blackout_end",
        &text,
        &[
            ("secs", V::F(secs)),
            ("reset", V::B(reset)),
            ("connections", V::U(n)),
        ],
    );
}

async fn commands(sh: Arc<Shared>, blackout: mpsc::UnboundedSender<f64>) {
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.as_slice() {
            [] => {}
            ["b", secs] => match seconds(secs) {
                Ok(secs) => {
                    let _ = blackout.send(secs);
                }
                Err(e) => note(&e),
            },
            ["r"] => sh.reset_all(),
            ["s"] => sh.report(),
            ["z"] => sh.zero(),
            ["q"] => sh.quit(),
            _ => note(&format!("{line}: the commands are b SECS, r, s, z and q")),
        }
    }
}

async fn totals(sh: Arc<Shared>) {
    let mut every = tokio::time::interval_at(Instant::now() + TOTAL_EVERY, TOTAL_EVERY);
    loop {
        every.tick().await;
        sh.tick();
    }
}

#[tokio::main]
async fn main() {
    let opts = match parse(std::env::args().skip(1)) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("badnet: {e}\n\n{USAGE}");
            std::process::exit(2);
        }
    };
    seed();
    let listener = match TcpListener::bind(&opts.listen).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("badnet: listening on {}: {e}", opts.listen);
            std::process::exit(1);
        }
    };
    let (link, _) = watch::channel(Link::default());
    let read_size = opts
        .rate
        .map_or(READ, |r| ((r / 20.0) as usize).clamp(1024, READ));
    let sh = Arc::new(Shared {
        start: Instant::now(),
        stats: Mutex::default(),
        link,
        buckets: [opts.rate.map(Bucket::new), opts.rate.map(Bucket::new)],
        read_size,
        next_id: AtomicU64::new(1),
        opts,
    });
    sh.started();
    let (blackout, asked) = mpsc::unbounded_channel();
    tokio::spawn(blackouts(sh.clone(), asked));
    tokio::spawn(commands(sh.clone(), blackout));
    tokio::spawn(totals(sh.clone()));
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((client, _)) => {
                    tokio::spawn(serve(sh.clone(), client));
                }
                Err(e) => {
                    note(&format!("accepting: {e}"));
                    sleep(Duration::from_millis(100)).await;
                }
            },
            _ = tokio::signal::ctrl_c() => sh.quit(),
        }
    }
}
