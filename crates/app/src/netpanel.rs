//! The environment tab's connection: the status bar's latency, which opens
//! the connection's details: its latency over the last minutes, what its
//! connections carry each second and have carried since the app started,
//! compressed and not, by kind, and how often they dropped and were taken
//! up again (netstats). Low Data Mode is marked beside the latency, and
//! chosen at the top of the details (lowdata).

use std::collections::VecDeque;
use std::time::{Duration, Instant, SystemTime};

use gpui::{
    Context, Entity, IntoElement, ParentElement, Render, SharedString, Styled, Task, Window, div,
    prelude::*, px,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::popover::Popover;
use gpui_component::{Selectable, Sizable};
use gpui_component::{h_flex, v_flex};

use crate::model::Tone;
use crate::netstats::{self, Counts, Kind};
use crate::palette::{self, Palette};

/// How many latencies are kept: two minutes of them at latency::EVERY,
/// twelve in Low Data Mode.
const KEPT: usize = 24;

/// How often the open details are read again, and how far back a rate
/// looks.
const TICK: Duration = Duration::from_secs(1);
const RATE_OVER: Duration = Duration::from_secs(5);

/// The status bar's latency, which opens the details.
pub struct NetChip {
    place: String,
    name: String,
    env: String,
    latency: Option<f64>,
    history: VecDeque<Option<f64>>,
    /// Whether the connection is being made again, and why.
    reconnecting: Option<String>,
    panel: Option<Entity<NetPanel>>,
}

impl NetChip {
    /// The chip of an environment, env, of the place whose ID is place and
    /// whose name is name.
    pub fn new(place: &str, name: &str, env: &str) -> NetChip {
        NetChip {
            place: place.to_string(),
            name: name.to_string(),
            env: env.to_string(),
            latency: None,
            history: VecDeque::new(),
            reconnecting: None,
            panel: None,
        }
    }

    /// A latency timed, or none when it could not be.
    pub fn timed(&mut self, ms: Option<f64>, cx: &mut Context<Self>) {
        self.latency = ms;
        self.history.push_back(ms);
        while self.history.len() > KEPT {
            self.history.pop_front();
        }
        if let Some(p) = &self.panel {
            let history = self.history.clone();
            p.update(cx, |p, cx| {
                p.history = history;
                cx.notify();
            });
        }
        cx.notify();
    }

    /// Whether the editor folder's connection is being made again, and why.
    pub fn set_reconnecting(&mut self, why: Option<String>, cx: &mut Context<Self>) {
        if self.reconnecting != why {
            self.reconnecting = why;
            cx.notify();
        }
    }

    fn set_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.panel = open.then(|| {
            let (place, name, env) = (self.place.clone(), self.name.clone(), self.env.clone());
            let history = self.history.clone();
            cx.new(|cx| NetPanel::new(place, name, env, history, cx))
        });
        cx.notify();
    }
}

impl Render for NetChip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette::of(cx);
        let (tone, icon, text): (Tone, &str, SharedString) =
            match (&self.reconnecting, self.latency) {
                (Some(_), _) => (Tone::Bad, "signal-low", "Reconnecting".into()),
                (None, Some(ms)) => {
                    let (t, icon) = crate::latency::rating(ms);
                    (t, icon, format!("{} ms", ms.round()).into())
                }
                (None, None) => (Tone::Idle, "signal-low", "— ms".into()),
            };
        let color = crate::ui::tone(tone, &p);
        let me = cx.entity().downgrade();
        let panel = self.panel.clone();
        let low = crate::lowdata::on().then(|| {
            div()
                .px(px(4.))
                .rounded(px(3.))
                .border_1()
                .border_color(p.accent)
                .text_color(p.accent)
                .text_size(px(9.5))
                .line_height(px(13.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child("Low Data")
        });
        Popover::new("net-chip")
            .anchor(gpui::Anchor::BottomRight)
            .open(panel.is_some())
            .on_open_change(move |open, _, cx| {
                let _ = me.update(cx, |c, cx| c.set_open(*open, cx));
            })
            .trigger(
                Button::new("net-chip-button")
                    .ghost()
                    .xsmall()
                    .selected(panel.is_some())
                    .debug_selector(|| "net-chip".into())
                    .children(low)
                    .child(
                        gpui_component::Icon::empty()
                            .path(crate::assets::icon(icon))
                            .text_color(color)
                            .xsmall(),
                    )
                    .child(text)
                    .text_size(px(11.))
                    .text_color(color)
                    .tooltip("Connection details"),
            )
            .content(move |_, _, _| match &panel {
                Some(p) => p.clone().into_any_element(),
                None => div().into_any_element(),
            })
    }
}

/// The details, read again every second while open.
pub struct NetPanel {
    place: String,
    /// The place's name, as the window shows it.
    name: String,
    env: String,
    history: VecDeque<Option<f64>>,
    /// The totals each second, for the rates.
    samples: VecDeque<(Instant, u64, u64)>,
    counts: Vec<(Kind, Counts)>,
    _tick: Task<()>,
}

impl NetPanel {
    fn new(
        place: String,
        name: String,
        env: String,
        history: VecDeque<Option<f64>>,
        cx: &mut Context<Self>,
    ) -> NetPanel {
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                if this.update(cx, |p, cx| p.read(cx)).is_err() {
                    return;
                }
            }
        });
        let mut panel = NetPanel {
            place,
            name,
            env,
            history,
            samples: VecDeque::new(),
            counts: vec![],
            _tick: tick,
        };
        panel.sample();
        panel
    }

    fn sample(&mut self) {
        self.counts = netstats::environment(&self.place, &self.env);
        let total = self.total();
        let now = Instant::now();
        self.samples.push_back((now, total.received, total.sent));
        while self
            .samples
            .front()
            .is_some_and(|s| now.duration_since(s.0) > RATE_OVER + TICK)
        {
            self.samples.pop_front();
        }
    }

    fn read(&mut self, cx: &mut Context<Self>) {
        self.sample();
        cx.notify();
    }

    fn total(&self) -> Counts {
        let mut t = Counts::default();
        for (_, c) in &self.counts {
            t.add(c);
        }
        t
    }

    /// Bytes a second received and sent, over the samples kept.
    fn rates(&self) -> Option<(f64, f64)> {
        let (first, last) = (self.samples.front()?, self.samples.back()?);
        let secs = last.0.duration_since(first.0).as_secs_f64();
        (secs >= 0.5).then(|| {
            (
                (last.1 - first.1) as f64 / secs,
                (last.2 - first.2) as f64 / secs,
            )
        })
    }
}

/// A size in bytes, in binary units.
pub fn bytes(n: u64) -> String {
    const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];
    if n < 1024 {
        return format!("{n} B");
    }
    let mut v = n as f64 / 1024.;
    let mut i = 0;
    while v >= 1024. && i < UNITS.len() - 1 {
        v /= 1024.;
        i += 1;
    }
    if v >= 100. {
        format!("{} {}", v.round(), UNITS[i])
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}

/// A rate in bytes a second, in KiB/s.
pub fn rate(per_sec: f64) -> String {
    let k = per_sec / 1024.;
    if k >= 100. {
        format!("{} KiB/s", k.round())
    } else {
        format!("{k:.1} KiB/s")
    }
}

/// How much less went than would have without compression, as a
/// percentage; none when nothing was compressed.
pub fn saved(plain: u64, wire: u64) -> Option<u64> {
    (plain > wire && plain > 0).then(|| ((plain - wire) * 100) / plain)
}

fn ago(at: SystemTime) -> String {
    let secs = SystemTime::now()
        .duration_since(at)
        .unwrap_or_default()
        .as_secs();
    match secs {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", secs / 60),
        _ => format!("{} h ago", secs / 3600),
    }
}

impl Render for NetPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette::of(cx);
        let total = self.total();
        let up = total.open > 0;
        let head = h_flex()
            .gap(px(6.))
            .pb(px(8.))
            .mx(px(-4.))
            .px(px(10.))
            .border_b_1()
            .border_color(p.border)
            .text_color(p.muted)
            .child(
                div()
                    .size(px(7.))
                    .rounded_full()
                    .bg(if up { p.good } else { p.bad }),
            )
            .child(
                div()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(p.text)
                    .child(if up { "Connected" } else { "Not connected" }),
            )
            .child(if total.wire {
                "· Hangar wire, compressed"
            } else {
                "· WebSocket"
            })
            .child(div().flex_1())
            .child(self.name.clone());
        v_flex()
            .w(px(400.))
            .pt(px(2.))
            .text_size(px(12.))
            .child(head)
            .child(
                v_flex()
                    .px(px(4.))
                    .child(low_data(&p, cx))
                    .child(latency(&self.history, &p))
                    .child(traffic(&total, self.rates(), &p))
                    .child(kinds(&self.counts, &p))
                    .child(drops(&total, &p))
                    .child(
                        div()
                            .mt(px(8.))
                            .mx(px(-4.))
                            .px(px(8.))
                            .pt(px(7.))
                            .border_t_1()
                            .border_color(p.border)
                            .text_size(px(11.))
                            .text_color(p.muted)
                            .child("Since Hangar started. Other requests to the server are not counted."),
                    ),
            )
    }
}

/// A section's name, as the details head each.
fn section(title: &str, p: &Palette) -> gpui::Div {
    div()
        .text_size(px(10.5))
        .text_color(p.muted)
        .child(title.to_uppercase())
}

/// Low Data Mode: Automatic, On or Off, and whether it is on and why.
fn low_data(p: &Palette, cx: &mut Context<NetPanel>) -> impl IntoElement {
    use crate::settings::{LowData, Settings};
    let chosen = crate::lowdata::choice();
    let seg = |id: &'static str, label: &'static str, value: LowData| {
        let on = chosen == value;
        div()
            .id(id)
            .px(px(8.))
            .text_size(px(11.))
            .cursor_pointer()
            .when(on, |d| d.bg(p.accent).text_color(p.on_accent))
            .when(!on, |d| d.text_color(p.muted).hover(|s| s.bg(p.surface_2)))
            .child(label)
            .on_click(cx.listener(move |_, _, _, cx| {
                Settings::update(cx, |v| v.low_data = value);
                cx.notify();
            }))
    };
    v_flex()
        .child(
            h_flex()
                .mt(px(4.))
                .gap(px(8.))
                .child(section("Low Data Mode", p))
                .child(div().flex_1())
                .child(
                    h_flex()
                        .rounded(px(5.))
                        .border_1()
                        .border_color(p.border_strong)
                        .overflow_hidden()
                        .child(seg("low-data-auto", "Automatic", LowData::Automatic))
                        .child(seg("low-data-on", "On", LowData::On))
                        .child(seg("low-data-off", "Off", LowData::Off)),
                ),
        )
        .child(note(
            crate::lowdata::describe(crate::lowdata::why(), chosen).to_string(),
            p,
        ))
}

/// How tall a latency's bar is, of height: on a log scale, so the usual
/// tens of milliseconds still show beside a spike of hundreds.
fn bar_height(ms: f64, top: f64, height: f64) -> f64 {
    (height * (1. + ms / 20.).ln() / (1. + top / 20.).ln()).clamp(2., height)
}

fn latency(history: &VecDeque<Option<f64>>, p: &Palette) -> impl IntoElement {
    let ms: Vec<f64> = history.iter().flatten().copied().collect();
    let now = history.back().copied().flatten();
    let min = ms.iter().copied().reduce(f64::min);
    let max = ms.iter().copied().reduce(f64::max);
    let avg = (!ms.is_empty()).then(|| ms.iter().sum::<f64>() / ms.len() as f64);
    let top = max.unwrap_or(0.).max(150.);
    let color = |v: f64| crate::ui::tone(crate::latency::rating(v).0, p);
    let n = |v: Option<f64>| v.map_or("—".to_string(), |v| v.round().to_string());
    v_flex()
        .child(section("Latency", p).mt(px(8.)).mb(px(3.)))
        .child(
            h_flex()
                .gap(px(8.))
                .items_end()
                .child(
                    div()
                        .text_size(px(18.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(now.map_or(p.muted, color))
                        .child(match now {
                            Some(v) => format!("{} ms", v.round()),
                            None => "—".into(),
                        }),
                )
                .child(div().flex_1())
                .child(div().text_size(px(11.5)).text_color(p.muted).child(format!(
                    "min {} · avg {} · max {} ms",
                    n(min),
                    n(avg),
                    n(max)
                ))),
        )
        .child(
            h_flex()
                .mt(px(4.))
                .h(px(28.))
                .gap(px(2.))
                .items_end()
                .children((0..KEPT).map(|i| {
                    // The newest at the right; before the first, nothing.
                    let at = (i + history.len()).checked_sub(KEPT);
                    let bar = div().flex_1().rounded(px(1.));
                    match at.map(|at| history[at]) {
                        Some(Some(v)) => bar
                            .h(px(bar_height(v, top, 28.) as f32))
                            .bg(color(v).opacity(0.7)),
                        _ => bar.h(px(2.)).bg(p.idle),
                    }
                })),
        )
        .child(
            h_flex()
                .mt(px(2.))
                .text_size(px(10.))
                .text_color(p.muted)
                .child(format!(
                    "{} min ago",
                    KEPT as u64 * crate::latency::every().as_secs() / 60
                ))
                .child(div().flex_1())
                .child("Now"),
        )
}

/// A row of the details' tables: a label, then two right-aligned columns.
fn row(
    label: impl IntoElement,
    a: gpui::AnyElement,
    b: gpui::AnyElement,
    p: &Palette,
) -> gpui::Div {
    h_flex()
        .gap(px(8.))
        .py(px(2.))
        .text_size(px(11.5))
        .text_color(p.text)
        .child(div().flex_1().child(label))
        .child(h_flex().w(px(84.)).justify_end().child(a))
        .child(h_flex().w(px(84.)).justify_end().child(b))
}

/// A table's head: its section's name, and its columns'.
fn head(title: &str, p: &Palette) -> gpui::Div {
    h_flex()
        .gap(px(8.))
        .mt(px(10.))
        .mb(px(1.))
        .text_size(px(10.5))
        .text_color(p.muted)
        .child(div().flex_1().child(title.to_uppercase()))
        .child(h_flex().w(px(84.)).justify_end().child("Received"))
        .child(h_flex().w(px(84.)).justify_end().child("Sent"))
}

fn text(s: impl Into<SharedString>) -> gpui::AnyElement {
    div().child(s.into()).into_any_element()
}

fn none(p: &Palette) -> gpui::AnyElement {
    div().text_color(p.muted).child("—").into_any_element()
}

fn note(s: String, p: &Palette) -> gpui::Div {
    div()
        .pt(px(3.))
        .text_size(px(11.))
        .text_color(p.muted)
        .child(s)
}

fn traffic(total: &Counts, rates: Option<(f64, f64)>, p: &Palette) -> impl IntoElement {
    let (down, up) = rates.unwrap_or_default();
    v_flex()
        .child(head("Data", p))
        .child(row("Now", text(rate(down)), text(rate(up)), p))
        .child(row(
            "Total",
            text(bytes(total.received)),
            text(bytes(total.sent)),
            p,
        ))
        .child(
            row(
                "Before compression",
                text(bytes(total.received_plain)),
                text(bytes(total.sent_plain)),
                p,
            )
            .text_color(p.muted),
        )
        .when_some(saved(total.received_plain, total.received), |d, s| {
            d.child(note(
                format!("Compression saved {s}% of what was received."),
                p,
            ))
        })
}

fn kinds(counts: &[(Kind, Counts)], p: &Palette) -> impl IntoElement {
    v_flex()
        .child(head("Connections", p))
        .children(counts.iter().map(|(k, c)| {
            let label = h_flex().gap(px(6.)).child(k.label()).child(
                div()
                    .text_size(px(11.))
                    .text_color(p.muted)
                    .child(match (c.open, c.paused) {
                        (_, 1..) if *k == Kind::Desktop => "Not shown".to_string(),
                        (0, 0) if c.opened == 0 => "Not open".to_string(),
                        (0, 0) => "Closed".to_string(),
                        (n, 0) => format!("{n} open"),
                        (n, m) => format!("{n} open · {m} paused"),
                    }),
            );
            if c.opened == 0 {
                return row(label, none(p), none(p), p);
            }
            // The environment list's requests are not counted, only what
            // comes.
            let sent = if *k == Kind::Events {
                none(p)
            } else {
                text(bytes(c.sent))
            };
            row(label, text(bytes(c.received)), sent, p)
        }))
}

fn drops(total: &Counts, p: &Palette) -> impl IntoElement {
    let reopened = total.dropped.saturating_sub(total.resumed);
    let kv = |label: &'static str, n: u64| {
        h_flex()
            .py(px(2.))
            .text_size(px(11.5))
            .text_color(p.text)
            .child(div().flex_1().child(label))
            .child(n.to_string())
    };
    v_flex()
        .child(section("Reconnects", p).mt(px(10.)).mb(px(3.)))
        .child(kv("Dropped", total.dropped))
        .child(kv("Resumed where they left off", total.resumed))
        .child(kv("Opened afresh", reopened))
        .when_some(total.last_drop.clone(), |d, (at, why)| {
            d.child(note(format!("Last dropped {}: {why}.", ago(at)), p))
        })
}
