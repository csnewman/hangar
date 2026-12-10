//! A VNC (RFB 3.8) client for an environment's Linux desktop, over the
//! client API's desktop WebSocket (api/client.yaml) on a
//! thread of its own. The guest's wayvnc asks no password: reaching the
//! socket is the permission. Pixels come as Raw, CopyRect or ZRLE into one
//! framebuffer, BGRA as the window draws it, or in Low Data Mode as Tight,
//! JPEG mostly, a few frames a second at most; the desktop's size changing
//! comes as DesktopSize. Frames are asked for only while the desktop is
//! shown. Pointer and key events and the clipboard go back.

use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;

use crate::ws::Message;

/// The desktop's pixels: BGRA, a row after another, and a count of the
/// changes, so the window draws them once each.
#[derive(Debug, Default)]
pub struct Framebuffer {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
    pub version: u64,
}

impl Framebuffer {
    fn resize(&mut self, width: usize, height: usize) {
        self.width = width;
        self.height = height;
        self.pixels = vec![0; width * height * 4];
        self.version += 1;
    }

    /// Writes a rectangle of BGRA pixels, those outside the framebuffer
    /// left out.
    pub fn put(&mut self, x: usize, y: usize, w: usize, h: usize, bgra: &[u8]) {
        for row in 0..h {
            let fy = y + row;
            if fy >= self.height || x >= self.width {
                continue;
            }
            let n = w.min(self.width - x);
            let from = &bgra[row * w * 4..row * w * 4 + n * 4];
            let at = (fy * self.width + x) * 4;
            self.pixels[at..at + n * 4].copy_from_slice(from);
        }
    }

    /// Copies a rectangle from elsewhere in the framebuffer, as CopyRect
    /// asks.
    pub fn copy(&mut self, sx: usize, sy: usize, x: usize, y: usize, w: usize, h: usize) {
        if sx + w > self.width || sy + h > self.height || x + w > self.width || y + h > self.height
        {
            return;
        }
        let mut rect = vec![0u8; w * h * 4];
        for row in 0..h {
            let at = ((sy + row) * self.width + sx) * 4;
            rect[row * w * 4..(row + 1) * w * 4].copy_from_slice(&self.pixels[at..at + w * 4]);
        }
        self.put(x, y, w, h, &rect);
    }
}

/// What the desktop says.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// Connected: the desktop's name and size.
    Ready {
        name: String,
        width: usize,
        height: usize,
    },
    /// The framebuffer changed.
    Frame,
    /// Text copied on the desktop.
    Clipboard(String),
    Bell,
    /// The connection ended, and why.
    Ended(String),
}

/// What is sent to the desktop.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// Where the pointer is, in the framebuffer's pixels, and which buttons
    /// are down (1 left, 2 middle, 4 right, 8 and 16 the wheel up and down).
    Pointer {
        x: u16,
        y: u16,
        buttons: u8,
    },
    /// A key, by its X keysym, down or up.
    Key {
        keysym: u32,
        down: bool,
    },
    /// Text for the desktop's clipboard.
    Paste(String),
    /// Whether the desktop is shown: frames are asked for only while it is.
    Show(bool),
    /// Whether Low Data Mode is on: frames as Tight's JPEG, a few a second
    /// at most.
    LowData(bool),
    Close,
}

/// A desktop's connection, closed when this is dropped.
pub struct Connection {
    tx: Sender<Command>,
}

impl Connection {
    /// Connects, calling events with what the desktop says (from the
    /// connection's thread) until it returns false.
    pub fn open(
        url: String,
        auth: String,
        fb: Arc<Mutex<Framebuffer>>,
        events: impl Fn(Event) -> bool + Send + 'static,
    ) -> Connection {
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let why = match run(&url, &auth, &rx, &fb, &events) {
                Ok(()) => return,
                Err(e) => e,
            };
            events(Event::Ended(why));
        });
        Connection { tx }
    }

    pub fn send(&self, c: Command) {
        let _ = self.tx.send(c);
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        let _ = self.tx.send(Command::Close);
    }
}

/// The socket's bytes as a stream, read a message at a time; what the
/// window asks is sent while waiting for more, and the next frame asked
/// for once it may be.
struct Wire<'a> {
    ws: crate::ws::Wire,
    buf: Vec<u8>,
    at: usize,
    rx: &'a Receiver<Command>,
    fb: &'a Mutex<Framebuffer>,
    /// Whether the session has begun: encodings and frames may be asked.
    ready: bool,
    /// Whether the desktop is shown, and whether a frame is owed it once it
    /// is: incremental, or the whole desktop.
    shown: bool,
    owed: Option<bool>,
    /// Whether Low Data Mode is on, and whether the encodings sent say so.
    low: bool,
    low_sent: bool,
    /// When a frame was last asked for.
    asked_at: Option<Instant>,
}

impl Drop for Wire<'_> {
    fn drop(&mut self) {
        if !self.shown
            && let Some(m) = self.ws.meter()
        {
            m.paused(false);
        }
    }
}

/// How the wire's reading ended, short of an error: the window closed it.
const CLOSED: &str = "closed";

impl Wire<'_> {
    /// Sends what the window has asked, saying whether it asked to close.
    fn commands(&mut self) -> Result<(), String> {
        loop {
            let msg = match self.rx.try_recv() {
                Ok(Command::Pointer { x, y, buttons }) => {
                    let mut b = vec![5, buttons];
                    b.extend(x.to_be_bytes());
                    b.extend(y.to_be_bytes());
                    b
                }
                Ok(Command::Key { keysym, down }) => {
                    let mut b = vec![4, u8::from(down), 0, 0];
                    b.extend(keysym.to_be_bytes());
                    b
                }
                Ok(Command::Paste(text)) => {
                    // RFB's clipboard is Latin-1: what it cannot hold is
                    // left out.
                    let latin: Vec<u8> = text
                        .chars()
                        .filter_map(|c| u8::try_from(u32::from(c)).ok())
                        .collect();
                    let mut b = vec![6, 0, 0, 0];
                    b.extend((latin.len() as u32).to_be_bytes());
                    b.extend(latin);
                    b
                }
                Ok(Command::Show(shown)) => {
                    if shown != self.shown
                        && let Some(m) = self.ws.meter()
                    {
                        m.paused(!shown);
                    }
                    self.shown = shown;
                    continue;
                }
                Ok(Command::LowData(low)) => {
                    self.low = low;
                    continue;
                }
                Ok(Command::Close) | Err(TryRecvError::Disconnected) => {
                    self.ws.close();
                    return Err(CLOSED.into());
                }
                Err(TryRecvError::Empty) => break,
            };
            if let Err(why) = self.write(&msg) {
                self.recover(why)?;
            }
        }
        self.due()
    }

    /// Sends the encodings again if the mode changed, and asks for the
    /// frame owed once the desktop is shown and, in Low Data Mode, the
    /// last was asked long enough ago.
    fn due(&mut self) -> Result<(), String> {
        if !self.ready {
            return Ok(());
        }
        if self.low != self.low_sent {
            self.low_sent = self.low;
            let enc = encodings(self.low);
            if let Err(why) = self.write(&enc) {
                self.recover(why)?;
            }
        }
        let gap = if self.low {
            crate::lowdata::FRAME_EVERY
        } else {
            std::time::Duration::ZERO
        };
        let Some(incremental) = self.owed else {
            return Ok(());
        };
        if !self.shown || self.asked_at.is_some_and(|t| t.elapsed() < gap) {
            return Ok(());
        }
        self.owed = None;
        self.asked_at = Some(Instant::now());
        let (width, height) = {
            let f = self.fb.lock().unwrap();
            (f.width as u16, f.height as u16)
        };
        let mut b = vec![3, u8::from(incremental), 0, 0, 0, 0];
        b.extend(width.to_be_bytes());
        b.extend(height.to_be_bytes());
        if let Err(why) = self.write(&b) {
            self.recover(why)?;
        }
        Ok(())
    }

    fn write(&mut self, b: &[u8]) -> Result<(), String> {
        self.ws.send(Message::Binary(b.to_vec()))
    }

    /// Takes a lost connection up again over Hangar's wire, waiting longer
    /// between tries, until it is or cannot be: what is pointed and typed
    /// meanwhile is dropped, not sent late.
    fn recover(&mut self, why: String) -> Result<(), String> {
        let mut wait = std::time::Duration::from_millis(500);
        loop {
            if !self.ws.resumable() {
                return Err(why);
            }
            let until = std::time::Instant::now() + wait;
            loop {
                let left = until.saturating_duration_since(std::time::Instant::now());
                if left.is_zero() {
                    break;
                }
                match self.rx.recv_timeout(left) {
                    Ok(Command::Close) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        self.ws.close();
                        return Err(CLOSED.into());
                    }
                    Ok(_) => {}
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => break,
                }
            }
            match self.ws.resume() {
                Ok(()) => return Ok(()),
                Err(_) if self.ws.resumable() => {
                    wait = (wait * 2).min(std::time::Duration::from_secs(10));
                }
                Err(_) => return Err(why),
            }
        }
    }

    /// Waits until n bytes are there.
    fn fill(&mut self, n: usize) -> Result<(), String> {
        while self.buf.len() - self.at < n {
            self.commands()?;
            match self.ws.read() {
                Ok(Some(Message::Binary(b))) => {
                    if self.at > 0 && self.at == self.buf.len() {
                        self.buf.clear();
                        self.at = 0;
                    }
                    self.buf.extend_from_slice(&b);
                }
                Ok(Some(Message::Close(_, why))) => {
                    return Err(if why.is_empty() {
                        "the desktop closed the connection".into()
                    } else {
                        why
                    });
                }
                Ok(_) => {}
                Err(why) => self.recover(why)?,
            }
        }
        Ok(())
    }

    fn take(&mut self, n: usize) -> Result<Vec<u8>, String> {
        self.fill(n)?;
        let out = self.buf[self.at..self.at + n].to_vec();
        self.at += n;
        if self.at > 1 << 20 {
            self.buf.drain(..self.at);
            self.at = 0;
        }
        Ok(out)
    }

    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, String> {
        let b = self.take(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    fn u32(&mut self) -> Result<u32, String> {
        let b = self.take(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }
}

/// The encodings asked for, most wanted first: ZRLE, CopyRect, Raw, and
/// DesktopSize (the desktop resized); in Low Data Mode, Tight first, and
/// the JPEG quality it is to use.
const ENCODINGS: [i32; 4] = [16, 1, 0, -223];
const TIGHT: i32 = 7;
const JPEG_QUALITY_0: i32 = -32;

/// SetEncodings, for the mode.
fn encodings(low: bool) -> Vec<u8> {
    let mut list = Vec::new();
    if low {
        list.push(TIGHT);
    }
    list.extend(ENCODINGS);
    if low {
        list.push(JPEG_QUALITY_0 + i32::from(crate::lowdata::JPEG_QUALITY));
    }
    let mut enc = vec![2, 0];
    enc.extend((list.len() as u16).to_be_bytes());
    for e in list {
        enc.extend(e.to_be_bytes());
    }
    enc
}

fn run(
    url: &str,
    auth: &str,
    rx: &Receiver<Command>,
    fb: &Mutex<Framebuffer>,
    events: &impl Fn(Event) -> bool,
) -> Result<(), String> {
    let ws = crate::ws::Wire::connect(url, auth).map_err(|e| e.to_string())?;
    let mut w = Wire {
        ws,
        buf: Vec::new(),
        at: 0,
        rx,
        fb,
        ready: false,
        shown: true,
        owed: None,
        low: false,
        low_sent: false,
        asked_at: None,
    };
    let closed = |e: String| if e == CLOSED { Ok(()) } else { Err(e) };
    match session(&mut w, fb, events) {
        Ok(()) => Ok(()),
        Err(e) => closed(e),
    }
}

fn session(
    w: &mut Wire,
    fb: &Mutex<Framebuffer>,
    events: &impl Fn(Event) -> bool,
) -> Result<(), String> {
    // The versions, then no security, as wayvnc offers for the guest.
    let version = w.take(12)?;
    if !version.starts_with(b"RFB ") {
        return Err("not a VNC server".into());
    }
    w.write(b"RFB 003.008\n")?;
    let n = w.u8()? as usize;
    if n == 0 {
        let len = w.u32()? as usize;
        return Err(String::from_utf8_lossy(&w.take(len)?).into_owned());
    }
    let types = w.take(n)?;
    if !types.contains(&1) {
        return Err("the desktop requires a password, which is not supported".into());
    }
    w.write(&[1])?;
    if w.u32()? != 0 {
        let len = w.u32()? as usize;
        return Err(String::from_utf8_lossy(&w.take(len)?).into_owned());
    }
    // Shared: other viewers stay connected.
    w.write(&[1])?;
    let (width, height) = (w.u16()? as usize, w.u16()? as usize);
    w.take(16)?;
    let len = w.u32()? as usize;
    let name = String::from_utf8_lossy(&w.take(len)?).into_owned();
    // 32 bits a pixel, little-endian, red at 16: BGRA in memory.
    let mut format = vec![0, 0, 0, 0, 32, 24, 0, 1];
    format.extend(255u16.to_be_bytes());
    format.extend(255u16.to_be_bytes());
    format.extend(255u16.to_be_bytes());
    format.extend([16, 8, 0, 0, 0, 0]);
    w.write(&format)?;
    // Commands sent before the session began (whether it is shown, the
    // mode) are taken first, so the encodings say the mode from the start.
    w.commands()?;
    w.low_sent = w.low;
    w.write(&encodings(w.low))?;
    fb.lock().unwrap().resize(width, height);
    if !events(Event::Ready {
        name,
        width,
        height,
    }) {
        return Ok(());
    }
    let mut zrle = flate2::Decompress::new(true);
    let mut tight = Tight::default();
    w.ready = true;
    w.owed = Some(false);
    w.due()?;
    loop {
        match w.u8()? {
            0 => {
                w.take(1)?;
                let rects = w.u16()?;
                for _ in 0..rects {
                    rect(w, fb, &mut zrle, &mut tight)?;
                }
                fb.lock().unwrap().version += 1;
                if !events(Event::Frame) {
                    return Ok(());
                }
                w.owed = Some(true);
                w.due()?;
            }
            1 => {
                w.take(3)?;
                let n = w.u16()? as usize;
                w.take(n * 6)?;
            }
            2 => {
                if !events(Event::Bell) {
                    return Ok(());
                }
            }
            3 => {
                w.take(3)?;
                let len = w.u32()? as usize;
                let text: String = w.take(len)?.into_iter().map(char::from).collect();
                if !events(Event::Clipboard(text)) {
                    return Ok(());
                }
            }
            t => {
                return Err(format!("unknown message type from the desktop ({t})"));
            }
        }
    }
}

/// Reads one rectangle of an update into the framebuffer.
fn rect(
    w: &mut Wire,
    fb: &Mutex<Framebuffer>,
    zrle: &mut flate2::Decompress,
    tight: &mut Tight,
) -> Result<(), String> {
    let (x, y) = (w.u16()? as usize, w.u16()? as usize);
    let (rw, rh) = (w.u16()? as usize, w.u16()? as usize);
    let encoding = w.u32()? as i32;
    match encoding {
        0 => {
            let mut px = w.take(rw * rh * 4)?;
            opaque(&mut px);
            fb.lock().unwrap().put(x, y, rw, rh, &px);
        }
        1 => {
            let (sx, sy) = (w.u16()? as usize, w.u16()? as usize);
            fb.lock().unwrap().copy(sx, sy, x, y, rw, rh);
        }
        16 => {
            let len = w.u32()? as usize;
            let data = w.take(len)?;
            let mut out = Vec::new();
            inflate(zrle, &data, &mut out)?;
            let px = zrle_tiles(&out, rw, rh)?;
            fb.lock().unwrap().put(x, y, rw, rh, &px);
        }
        TIGHT => {
            let px = tight.rect(w, rw, rh)?;
            fb.lock().unwrap().put(x, y, rw, rh, &px);
        }
        -223 => fb.lock().unwrap().resize(rw, rh),
        e => {
            return Err(format!("unexpected pixel encoding from the desktop ({e})"));
        }
    }
    Ok(())
}

/// Sets every pixel's unused fourth byte, which the window takes as alpha.
fn opaque(bgra: &mut [u8]) {
    for p in bgra.as_chunks_mut::<4>().0 {
        p[3] = 255;
    }
}

/// Inflates a ZRLE rectangle's data with the connection's one zlib stream.
fn inflate(z: &mut flate2::Decompress, data: &[u8], out: &mut Vec<u8>) -> Result<(), String> {
    let mut input = data;
    let mut chunk = vec![0u8; 64 << 10];
    loop {
        let (before_in, before_out) = (z.total_in(), z.total_out());
        z.decompress(input, &mut chunk, flate2::FlushDecompress::Sync)
            .map_err(|e| e.to_string())?;
        let used = (z.total_in() - before_in) as usize;
        let made = (z.total_out() - before_out) as usize;
        out.extend_from_slice(&chunk[..made]);
        input = &input[used..];
        if input.is_empty() && made < chunk.len() {
            return Ok(());
        }
        if used == 0 && made == 0 {
            return Err("compressed pixel data ended early".into());
        }
    }
}

/// A ZRLE rectangle's tiles, 64 pixels square, as BGRA: each raw, one
/// colour, a palette packed into bits, or runs of a colour or of a
/// palette's colours. A pixel is three bytes (B, G, R).
pub fn zrle_tiles(data: &[u8], width: usize, height: usize) -> Result<Vec<u8>, String> {
    let mut out = vec![0u8; width * height * 4];
    let mut r = Reader { data, at: 0 };
    for ty in (0..height).step_by(64) {
        for tx in (0..width).step_by(64) {
            let (tw, th) = (64.min(width - tx), 64.min(height - ty));
            let mut tile = vec![[0u8; 4]; tw * th];
            let sub = r.u8()?;
            match sub {
                0 => {
                    for p in tile.iter_mut() {
                        *p = r.pixel()?;
                    }
                }
                1 => {
                    let c = r.pixel()?;
                    tile.fill(c);
                }
                2..=16 => {
                    let palette: Vec<[u8; 4]> =
                        (0..sub).map(|_| r.pixel()).collect::<Result<_, _>>()?;
                    let bits = match sub {
                        2 => 1,
                        3..=4 => 2,
                        _ => 4,
                    };
                    for row in 0..th {
                        let mut byte = 0u8;
                        let mut left = 0;
                        for col in 0..tw {
                            if left == 0 {
                                byte = r.u8()?;
                                left = 8;
                            }
                            left -= bits;
                            let i = (byte >> left) & ((1 << bits) - 1);
                            tile[row * tw + col] = *palette
                                .get(i as usize)
                                .ok_or("palette index out of range")?;
                        }
                    }
                }
                128 => {
                    let mut at = 0;
                    while at < tile.len() {
                        let c = r.pixel()?;
                        let n = r.run()?;
                        for p in tile.iter_mut().skip(at).take(n) {
                            *p = c;
                        }
                        at += n;
                    }
                }
                130..=255 => {
                    let palette: Vec<[u8; 4]> = (0..sub - 128)
                        .map(|_| r.pixel())
                        .collect::<Result<_, _>>()?;
                    let mut at = 0;
                    while at < tile.len() {
                        let i = r.u8()?;
                        let c = *palette
                            .get((i & 0x7f) as usize)
                            .ok_or("palette index out of range")?;
                        let n = if i & 0x80 != 0 { r.run()? } else { 1 };
                        for p in tile.iter_mut().skip(at).take(n) {
                            *p = c;
                        }
                        at += n;
                    }
                }
                s => return Err(format!("unknown ZRLE tile type ({s})")),
            }
            for row in 0..th {
                for col in 0..tw {
                    let at = ((ty + row) * width + tx + col) * 4;
                    out[at..at + 4].copy_from_slice(&tile[row * tw + col]);
                }
            }
        }
    }
    Ok(out)
}

struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn u8(&mut self) -> Result<u8, String> {
        let b = *self.data.get(self.at).ok_or("ZRLE data ended early")?;
        self.at += 1;
        Ok(b)
    }

    /// A compressed pixel: three bytes, B G R, made opaque.
    fn pixel(&mut self) -> Result<[u8; 4], String> {
        let b = self
            .data
            .get(self.at..self.at + 3)
            .ok_or("ZRLE data ended early")?;
        self.at += 3;
        Ok([b[0], b[1], b[2], 255])
    }

    /// A run's length: bytes added up while they are 255, then one more.
    fn run(&mut self) -> Result<usize, String> {
        let mut n = 1usize;
        loop {
            let b = self.u8()?;
            n += b as usize;
            if b != 255 {
                return Ok(n);
            }
        }
    }
}

/// Decodes Tight rectangles, keeping its four zlib streams from one to
/// the next as the server keeps its own.
#[derive(Default)]
pub struct Tight {
    streams: [Option<flate2::Decompress>; 4],
}

/// Where Tight's bytes come from: the socket, or a buffer (tests).
pub trait Source {
    fn take(&mut self, n: usize) -> Result<Vec<u8>, String>;
}

impl Source for Wire<'_> {
    fn take(&mut self, n: usize) -> Result<Vec<u8>, String> {
        Wire::take(self, n)
    }
}

impl Source for &[u8] {
    fn take(&mut self, n: usize) -> Result<Vec<u8>, String> {
        if self.len() < n {
            return Err("Tight data ended early".into());
        }
        let (a, b) = self.split_at(n);
        *self = b;
        Ok(a.to_vec())
    }
}

impl Tight {
    /// A rectangle as BGRA: one colour, JPEG, or pixels (three bytes, R G
    /// B) through a filter (copy, a palette, a gradient), zlib-compressed
    /// on one of the four streams unless under 12 bytes.
    pub fn rect(
        &mut self,
        src: &mut impl Source,
        width: usize,
        height: usize,
    ) -> Result<Vec<u8>, String> {
        let ctl = src.take(1)?[0];
        for (i, s) in self.streams.iter_mut().enumerate() {
            if ctl & (1 << i) != 0 {
                *s = None;
            }
        }
        let n = width * height;
        match ctl >> 4 {
            8 => {
                let c = src.take(3)?;
                let mut out = Vec::with_capacity(n * 4);
                for _ in 0..n {
                    out.extend([c[2], c[1], c[0], 255]);
                }
                Ok(out)
            }
            9 => {
                let len = compact(src)?;
                let data = src.take(len)?;
                let img = image::load_from_memory_with_format(&data, image::ImageFormat::Jpeg)
                    .map_err(|e| format!("a JPEG from the desktop: {e}"))?
                    .to_rgb8();
                if (img.width() as usize, img.height() as usize) != (width, height) {
                    return Err("a JPEG from the desktop is not its rectangle's size".into());
                }
                let mut out = Vec::with_capacity(n * 4);
                for p in img.pixels() {
                    out.extend([p[2], p[1], p[0], 255]);
                }
                Ok(out)
            }
            t if t & 8 == 0 => {
                let stream = (t & 3) as usize;
                let filter = if t & 4 != 0 { src.take(1)?[0] } else { 0 };
                match filter {
                    0 => {
                        let data = self.data(src, stream, n * 3)?;
                        Ok(data
                            .as_chunks::<3>()
                            .0
                            .iter()
                            .flat_map(|c| [c[2], c[1], c[0], 255])
                            .collect())
                    }
                    1 => {
                        let colours = src.take(1)?[0] as usize + 1;
                        let palette = src.take(colours * 3)?;
                        let row = if colours == 2 {
                            width.div_ceil(8)
                        } else {
                            width
                        };
                        let data = self.data(src, stream, row * height)?;
                        let mut out = Vec::with_capacity(n * 4);
                        for y in 0..height {
                            for x in 0..width {
                                let i = if colours == 2 {
                                    ((data[y * row + x / 8] >> (7 - x % 8)) & 1) as usize
                                } else {
                                    data[y * row + x] as usize
                                };
                                let c = palette
                                    .get(i * 3..i * 3 + 3)
                                    .ok_or("a Tight palette's index is past its colours")?;
                                out.extend([c[2], c[1], c[0], 255]);
                            }
                        }
                        Ok(out)
                    }
                    2 => {
                        let data = self.data(src, stream, n * 3)?;
                        Ok(gradient(&data, width, height))
                    }
                    f => Err(format!("unknown Tight filter from the desktop ({f})")),
                }
            }
            t => Err(format!("unknown Tight compression from the desktop ({t})")),
        }
    }

    /// A rectangle's data, size bytes once inflated.
    fn data(
        &mut self,
        src: &mut impl Source,
        stream: usize,
        size: usize,
    ) -> Result<Vec<u8>, String> {
        if size < 12 {
            return src.take(size);
        }
        let len = compact(src)?;
        let data = src.take(len)?;
        let z = self.streams[stream].get_or_insert_with(|| flate2::Decompress::new(true));
        let mut out = Vec::with_capacity(size);
        inflate(z, &data, &mut out)?;
        if out.len() != size {
            return Err("Tight data is not its rectangle's size".into());
        }
        Ok(out)
    }
}

/// A length in one to three bytes, seven bits each, the least first.
fn compact(src: &mut impl Source) -> Result<usize, String> {
    let mut len = 0usize;
    for i in 0..3 {
        let b = src.take(1)?[0];
        if i == 2 {
            return Ok(len | (b as usize) << 14);
        }
        len |= ((b & 0x7f) as usize) << (7 * i);
        if b & 0x80 == 0 {
            break;
        }
    }
    Ok(len)
}

/// Tight's gradient filter undone: each colour's part the difference from
/// left plus above less above-left, kept within a byte.
fn gradient(data: &[u8], width: usize, height: usize) -> Vec<u8> {
    let mut rgb = vec![0u8; width * height * 3];
    for y in 0..height {
        for x in 0..width {
            for c in 0..3 {
                let at = |x: usize, y: usize| rgb[(y * width + x) * 3 + c] as i32;
                let left = if x > 0 { at(x - 1, y) } else { 0 };
                let up = if y > 0 { at(x, y - 1) } else { 0 };
                let corner = if x > 0 && y > 0 { at(x - 1, y - 1) } else { 0 };
                let predicted = (left + up - corner).clamp(0, 255);
                let i = (y * width + x) * 3 + c;
                rgb[i] = (predicted as u8).wrapping_add(data[i]);
            }
        }
    }
    rgb.as_chunks::<3>()
        .0
        .iter()
        .flat_map(|c| [c[2], c[1], c[0], 255])
        .collect()
}

/// The X keysym for a key the window gives, by its name or its character.
pub fn keysym(key: &str, ch: Option<&str>) -> Option<u32> {
    let named = match key {
        "enter" => 0xff0d,
        "backspace" => 0xff08,
        "tab" => 0xff09,
        "escape" => 0xff1b,
        "delete" => 0xffff,
        "home" => 0xff50,
        "left" => 0xff51,
        "up" => 0xff52,
        "right" => 0xff53,
        "down" => 0xff54,
        "pageup" => 0xff55,
        "pagedown" => 0xff56,
        "end" => 0xff57,
        "insert" => 0xff63,
        "space" => 0x20,
        f if f.starts_with('f') && f.len() <= 3 => match f[1..].parse::<u32>() {
            Ok(n @ 1..=12) => 0xffbe + n - 1,
            _ => 0,
        },
        _ => 0,
    };
    if named != 0 {
        return Some(named);
    }
    let c = match ch.filter(|c| c.chars().count() == 1) {
        Some(c) => c.chars().next()?,
        None if key.chars().count() == 1 => key.chars().next()?,
        None => return None,
    };
    let cp = u32::from(c);
    Some(
        if (0x20..=0x7e).contains(&cp) || (0xa0..=0xff).contains(&cp) {
            cp
        } else {
            0x0100_0000 + cp
        },
    )
}

/// The keysyms of the modifiers held, pressed before a key and let go after.
pub const SHIFT: u32 = 0xffe1;
pub const CONTROL: u32 = 0xffe3;
pub const ALT: u32 = 0xffe9;
