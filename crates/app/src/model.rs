//! What the app shows of the places' environments: Home's cards and the
//! sidebar's rows, ranked by what needs the user most. Pure, so the rules
//! are tested apart from drawing.

use chrono::{DateTime, Utc};

use crate::api::{AgentSession, Environment};
use crate::place::{Connection, PlaceConfig, PlaceState};

/// How much an environment needs the user, most first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rank {
    Asking,
    Finished,
    Failed,
    Working,
    Starting,
    Running,
    Busy,
    Suspended,
    Stopped,
}

impl Rank {
    /// Whether it is among what needs the user.
    pub fn needs_you(self) -> bool {
        self <= Rank::Failed
    }
}

/// The colour a status is drawn in: the design's status dots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// Wants a decision.
    Wait,
    /// Done, to be looked at; or online.
    Good,
    Bad,
    /// Something is running.
    Busy,
    /// Nothing is happening.
    Idle,
    /// Kept for later: suspended. Drawn hollow.
    Ring,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineKind {
    /// What an agent asks.
    Question,
    Plain,
    /// Quieter detail.
    Muted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub text: String,
    pub kind: LineKind,
}

/// The one thing a card offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Answer,
    Review,
    Details,
    Suspend,
    Resume,
    Start,
    Stop,
    /// Back to its template's settings.
    Reset,
    Delete,
    /// Opens Tailscale's login link, where its start waits.
    SignIn,
}

/// The command that reaches an environment through its server's SSH
/// gateway, as the web UI gives it: by its name alone for its owner, and by
/// owner/name for anyone else; None when the server has no gateway.
pub fn ssh_command(me: &crate::api::Me, env: &crate::api::Environment) -> Option<String> {
    let gw = me.ssh.as_ref()?;
    let user = if env.owner == me.username {
        env.name.clone()
    } else {
        format!("{}/{}", env.owner, env.name)
    };
    Some(match gw.port {
        22 => format!("ssh {user}@{}", gw.host),
        port => format!("ssh {user}@{} -p {port}", gw.host),
    })
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Action::Answer => "Answer",
            Action::Review => "Review",
            Action::Details => "Details",
            Action::Suspend => "Suspend",
            Action::Resume => "Resume",
            Action::Start => "Start",
            Action::Stop => "Stop",
            Action::Reset => "Reset to Template",
            Action::Delete => "Delete",
            Action::SignIn => "Sign In",
        }
    }
}

/// An environment's dot: its ring is its machine (green running, amber
/// starting or changing, grey suspended or stopped, red failed) and its
/// centre what is in it: its agent's state while it runs (amber working,
/// indigo asking, green finished), its kept memory while it is suspended,
/// and nothing otherwise. A running machine with nothing happening and a
/// stopped one are both empty rings, green and grey.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mark {
    pub ring: Tone,
    /// None is an empty ring.
    pub fill: Option<Tone>,
}

impl Mark {
    pub fn empty(t: Tone) -> Mark {
        Mark {
            ring: t,
            fill: None,
        }
    }

    fn of(rank: Rank, tone: Tone) -> Mark {
        match rank {
            Rank::Asking | Rank::Finished | Rank::Working => Mark {
                ring: Tone::Good,
                fill: Some(tone),
            },
            Rank::Suspended => Mark {
                ring: Tone::Idle,
                fill: Some(Tone::Idle),
            },
            Rank::Running => Mark::empty(Tone::Good),
            Rank::Stopped => Mark::empty(Tone::Idle),
            Rank::Starting | Rank::Busy | Rank::Failed => Mark::empty(tone),
        }
    }
}

/// An environment as Home and the sidebar show it.
#[derive(Debug, Clone, PartialEq)]
pub struct Card {
    pub place: String,
    pub place_name: String,
    pub env: String,
    /// Its task, or its name when it has none.
    pub title: String,
    /// Whether the title is a task its agent set.
    pub agent_task: bool,
    pub name: String,
    /// What is said under the title: its name under a task, else its
    /// template.
    pub subtitle: String,
    pub lines: Vec<Line>,
    pub rank: Rank,
    /// The one colour it is summed up in, as a notice shows it.
    pub tone: Tone,
    /// Its dot, machine and agent apart.
    pub mark: Mark,
    /// The card's footer: "Asking · 3m".
    pub status: String,
    /// The sidebar row's second line: "Claude is asking: run the
    /// migration? · 3m".
    pub summary: String,
    pub action: Option<Action>,
    /// The agent's session the card is about, if any.
    pub session: Option<String>,
    /// Whether it is as last known, its place not being online.
    pub stale: bool,
    /// Whose it is, by username, and whether it is the user's own.
    pub owner: String,
    pub mine: bool,
    /// The template it was made from.
    pub template: String,
    /// How far a start's step is through, where it can be measured.
    pub progress: Option<f32>,
    /// Where its start waits for the owner to sign in.
    pub sign_in: Option<String>,
}

/// The session that says most about an environment: the most urgent, then
/// the latest.
fn lead(agents: &[AgentSession]) -> Option<&AgentSession> {
    let rank = |a: &AgentSession| match a.state.as_str() {
        "asking" if a.needs_you => 0,
        "finished" if a.needs_you => 1,
        "asking" => 2,
        "idle" | "finished" => 4,
        _ => 3,
    };
    agents
        .iter()
        .filter(|a| a.state != "ended")
        .min_by(|a, b| rank(a).cmp(&rank(b)).then(b.since.cmp(&a.since)))
}

fn agent_name(agent: &str) -> &str {
    match agent {
        "claude" => "Claude",
        "codex" => "Codex",
        other => other,
    }
}

/// How long ago a time was, in a few characters.
pub fn age(since: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let secs = (now - since).num_seconds().max(0);
    match secs {
        0..60 => "now".into(),
        60..3600 => format!("{}m", secs / 60),
        3600..86400 => format!("{}h", secs / 3600),
        86400..172800 => "yesterday".into(),
        _ => format!("{}d", secs / 86400),
    }
}

/// "2h ago", "yesterday", "just now".
pub fn ago(since: DateTime<Utc>, now: DateTime<Utc>) -> String {
    match age(since, now).as_str() {
        "now" => "just now".into(),
        "yesterday" => "yesterday".into(),
        a => format!("{a} ago"),
    }
}

fn start_step(step: &str) -> &str {
    match step {
        "download" => "Downloading the image",
        "unpack" => "Unpacking the image",
        "snapshot" => "Copying disk for rollback",
        "disks" => "Preparing disks",
        "boot" => "Booting",
        "network" => "Waiting for the network",
        "profile" => "Syncing profile",
        "tailscale" => "Joining the tailnet",
        "workspace" => "Setting up the workspace",
        _ => "Starting",
    }
}

/// The steps of a start, in the order they happen, as the web's start
/// progress names them.
const START_STEPS: [(&str, &str); 9] = [
    ("download", "Download image"),
    ("unpack", "Unpack image"),
    ("snapshot", "Copy disk for rollback"),
    ("disks", "Prepare disks"),
    ("boot", "Boot"),
    ("network", "Connect network"),
    ("profile", "Sync profile"),
    ("tailscale", "Join tailnet"),
    ("workspace", "Set up workspace"),
];

/// Where a start has got to with one of its steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepState {
    Done,
    Now,
    Later,
}

/// One step of a start, as its environment's tab lists them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartStep {
    pub label: &'static str,
    pub state: StepState,
}

/// The steps a start goes through and where it is in them: joining a
/// tailnet only where the environment asks to; a resume's boot is
/// resuming. Before a worker has it, every step is still to come.
pub fn start_steps(e: &Environment) -> Vec<StartStep> {
    let on = e.progress.as_ref().map(|p| p.step.as_str());
    let resuming = e
        .reason
        .as_deref()
        .is_some_and(|r| r.starts_with("resuming"));
    let shown: Vec<(&str, &'static str)> = START_STEPS
        .into_iter()
        .filter(|(s, _)| *s != "tailscale" || e.tailscale.is_some())
        .map(|(s, l)| (s, if s == "boot" && resuming { "Resume" } else { l }))
        .collect();
    let now = on.and_then(|on| shown.iter().position(|(s, _)| *s == on));
    shown
        .iter()
        .enumerate()
        .map(|(i, (_, label))| StartStep {
            label,
            state: match now {
                Some(n) if i < n => StepState::Done,
                Some(n) if i == n => StepState::Now,
                _ => StepState::Later,
            },
        })
        .collect()
}

/// What a start's step is doing, as its worker says it, from a capital:
/// "Cloning git@github.com:a/b.git: receiving objects".
pub fn start_reason(e: &Environment) -> Option<String> {
    let r = e.reason.as_deref().unwrap_or_default().trim();
    let mut c = r.chars();
    let first = c.next()?;
    Some(first.to_uppercase().chain(c).collect())
}

/// How far a start's step is through, where it can be measured: the
/// fraction done, and in words, "1.2 GB of 2.7 GB · 12 MB/s · 2 min left"
/// or "1,234 of 2,742 objects".
pub fn start_amount(e: &Environment) -> Option<(f32, String)> {
    let p = e.progress.as_ref()?;
    let (done, total) = (p.done.unwrap_or(0).max(0), p.total.filter(|t| *t > 0)?);
    let f = (done as f64 / total as f64).min(1.);
    let bytes = p.unit.as_deref() == Some("bytes");
    let mut words = if bytes {
        format!(
            "{} of {}",
            crate::docker::bytes(done as f64),
            crate::docker::bytes(total as f64)
        )
    } else {
        format!("{} of {} objects", grouped(done), grouped(total))
    };
    if let Some(rate) = p.rate.filter(|r| *r > 0.) {
        if bytes {
            words.push_str(&format!(" · {}/s", crate::docker::bytes(rate)));
        }
        let left = (total - done).max(0) as f64 / rate;
        words.push_str(&format!(" · {}", time_left(left)));
    }
    Some((f as f32, words))
}

/// A count with its thousands apart: 2,742.
fn grouped(n: i64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn time_left(seconds: f64) -> String {
    if seconds < 60. {
        format!("{} s left", seconds.round().max(1.))
    } else if seconds < 3600. {
        format!("{} min left", (seconds / 60.).round())
    } else {
        format!("{} h left", (seconds / 3600.).round())
    }
}

/// Where the owner signs in for a start to go on: Tailscale's login link.
pub fn start_sign_in(e: &Environment) -> Option<&str> {
    e.progress
        .as_ref()
        .and_then(|p| p.sign_in.as_deref())
        .filter(|u| !u.is_empty())
}

/// What a start's step is doing, as its worker says, with how much of it is
/// done: "Cloning git@github.com:a/b.git: receiving objects · 45%", or
/// that git has written nothing for a while. None when it says no more
/// than the step does.
fn start_detail(e: &Environment, step: &str) -> Option<String> {
    // "syncing the profile" says what "Syncing profile" does.
    let words = |s: &str| -> Vec<String> {
        s.split_whitespace()
            .map(str::to_lowercase)
            .filter(|w| !matches!(w.as_str(), "the" | "its" | "a"))
            .collect()
    };
    let reason = e.reason.as_deref().unwrap_or_default().trim();
    let mut detail = if reason.is_empty() || words(reason) == words(step) {
        String::new()
    } else {
        let mut c = reason.chars();
        c.next()
            .map(|f| f.to_uppercase().chain(c).collect())
            .unwrap_or_default()
    };
    if let Some(p) = &e.progress
        && let (Some(done), Some(total)) = (p.done, p.total)
        && total > 0
    {
        let pct = (done.clamp(0, total) * 100 / total).to_string() + "%";
        detail = if detail.is_empty() {
            pct
        } else {
            format!("{detail} · {pct}")
        };
    }
    (!detail.is_empty()).then_some(detail)
}

/// A step as the middle of a sentence: "Run the tests" becomes "run the
/// tests", and "API docs" stays as it is.
fn lower_first(s: &str) -> String {
    let mut chars = s.chars();
    let (Some(first), second) = (chars.next(), s.chars().nth(1)) else {
        return s.to_string();
    };
    if second.is_some_and(char::is_uppercase) {
        return s.to_string();
    }
    first.to_lowercase().chain(chars).collect()
}

fn line(text: impl Into<String>, kind: LineKind) -> Line {
    Line {
        text: text.into(),
        kind,
    }
}

fn capitalised(phase: &str) -> String {
    let mut c = phase.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

/// How an environment looks, apart from its lines.
struct Look {
    rank: Rank,
    tone: Tone,
    status: String,
    summary: String,
    action: Option<Action>,
}

/// An environment as Home shows it, at now.
pub fn card(place: &PlaceConfig, e: &Environment, now: DateTime<Utc>) -> Card {
    let mut lines = Vec::new();
    let lead = lead(&e.agents);
    let who = lead.map(|a| agent_name(&a.agent)).unwrap_or("The agent");
    let look = match (e.phase.as_str(), lead) {
        ("failed", _) => {
            let reason = e
                .reason
                .clone()
                .unwrap_or_else(|| "No error reported".into());
            lines.push(line(reason.clone(), LineKind::Plain));
            Look {
                rank: Rank::Failed,
                tone: Tone::Bad,
                status: "Failed to start".into(),
                summary: format!("Failed to start: {}", lower_first(&reason)),
                action: Some(Action::Details),
            }
        }
        // An agent that asks is asking until it is answered; once the user
        // has seen it, it is not among what needs them.
        ("running", Some(a)) if a.state == "asking" => {
            let question = match &a.step {
                Some(step) => format!("{who} asks: {}?", lower_first(step)),
                None => a
                    .message
                    .clone()
                    .unwrap_or_else(|| format!("{who} wants a decision")),
            };
            lines.push(line(question, LineKind::Question));
            if let (Some(_), Some(m)) = (&a.step, &a.message) {
                lines.push(line(m.clone(), LineKind::Muted));
            }
            let about = a
                .step
                .as_deref()
                .map(lower_first)
                .or(a.message.clone())
                .unwrap_or_default();
            Look {
                rank: if a.needs_you {
                    Rank::Asking
                } else {
                    Rank::Working
                },
                tone: Tone::Wait,
                status: format!("Asking · {}", age(a.since, now)),
                summary: format!("{who} is asking: {about}? · {}", age(a.since, now)),
                action: Some(Action::Answer),
            }
        }
        ("running", Some(a)) if a.state == "finished" && a.needs_you => {
            lines.push(line(format!("{who} finished its turn"), LineKind::Plain));
            Look {
                rank: Rank::Finished,
                tone: Tone::Good,
                status: format!("Finished · {}", age(a.since, now)),
                summary: format!("{who} finished · {}", age(a.since, now)),
                action: Some(Action::Review),
            }
        }
        ("running", Some(a))
            if a.state != "idle" && a.state != "finished" && a.state != "asking" =>
        {
            let step = a.step.clone().unwrap_or_else(|| "Thinking".into());
            lines.push(line(step.clone(), LineKind::Plain));
            Look {
                rank: Rank::Working,
                tone: Tone::Busy,
                status: format!("{who} working · {}", age(a.since, now)),
                summary: format!("{who} · {}", lower_first(&step)),
                action: None,
            }
        }
        ("running", lead) => {
            let (text, summary) = match lead {
                Some(_) => (
                    format!("{who} is waiting for a prompt"),
                    format!("{who} waiting"),
                ),
                None => ("No agent running".into(), "Running".into()),
            };
            lines.push(line(text, LineKind::Plain));
            Look {
                rank: Rank::Running,
                tone: Tone::Good,
                status: format!("Running · {}", age(e.updated_at, now)),
                summary: format!("{summary} · {}", age(e.updated_at, now)),
                action: Some(Action::Suspend),
            }
        }
        ("pending" | "starting", _) => {
            let step = e
                .progress
                .as_ref()
                .map(|p| start_step(&p.step))
                .unwrap_or("Waiting for a worker");
            lines.push(line(step, LineKind::Plain));
            if let Some(detail) = start_detail(e, step) {
                lines.push(line(detail, LineKind::Muted));
            }
            Look {
                rank: Rank::Starting,
                tone: Tone::Busy,
                status: "Starting".into(),
                summary: format!("Starting: {}", lower_first(step)),
                action: start_sign_in(e).map(|_| Action::SignIn),
            }
        }
        ("suspended", _) => {
            lines.push(line(
                format!("Suspended {}", ago(e.updated_at, now)),
                LineKind::Plain,
            ));
            lines.push(line("Memory saved to disk", LineKind::Muted));
            Look {
                rank: Rank::Suspended,
                tone: Tone::Ring,
                status: "Suspended".into(),
                summary: format!("Suspended {}", ago(e.updated_at, now)),
                action: Some(Action::Resume),
            }
        }
        ("stopped", _) => {
            lines.push(line(
                format!("Stopped {}", ago(e.updated_at, now)),
                LineKind::Plain,
            ));
            Look {
                rank: Rank::Stopped,
                tone: Tone::Idle,
                status: "Stopped".into(),
                summary: format!("Stopped {}", ago(e.updated_at, now)),
                action: Some(Action::Start),
            }
        }
        (phase, _) => {
            let label = capitalised(phase);
            lines.push(line(format!("{label}…"), LineKind::Plain));
            Look {
                rank: Rank::Busy,
                tone: Tone::Busy,
                summary: label.clone(),
                status: label,
                action: None,
            }
        }
    };
    let others = e
        .agents
        .iter()
        .filter(|a| a.state != "ended")
        .count()
        .saturating_sub(1);
    if others > 0 && e.phase == "running" {
        let s = if others == 1 { "" } else { "s" };
        lines.push(line(format!("{others} more session{s}"), LineKind::Muted));
    }
    if e.worker_online == Some(false) && e.phase == "running" {
        lines.push(line("Worker not responding", LineKind::Muted));
    }
    let starting = matches!(e.phase.as_str(), "pending" | "starting");
    Card {
        place: place.id.clone(),
        place_name: place.name.clone(),
        env: e.id.clone(),
        title: e
            .task
            .as_ref()
            .map(|t| t.text.clone())
            .unwrap_or_else(|| e.name.clone()),
        agent_task: e.task.as_ref().is_some_and(|t| t.set_by == "agent"),
        name: e.name.clone(),
        subtitle: match &e.task {
            Some(_) => e.name.clone(),
            None => e.template.clone(),
        },
        lines,
        rank: look.rank,
        tone: look.tone,
        mark: Mark::of(look.rank, look.tone),
        status: look.status,
        summary: look.summary,
        action: look.action,
        session: lead.map(|a| a.id.clone()),
        stale: false,
        owner: e.owner.clone(),
        mine: true,
        template: e.template.clone(),
        progress: starting.then(|| start_amount(e).map(|(f, _)| f)).flatten(),
        sign_in: starting
            .then(|| start_sign_in(e).map(str::to_string))
            .flatten(),
    }
}

/// A place's environments as cards, marked stale when the place cannot be
/// reached. One still connecting shows what it last had as it is.
fn cards_of(p: &PlaceConfig, s: &PlaceState, now: DateTime<Utc>) -> Vec<Card> {
    let stale = !matches!(s.connection, Connection::Online | Connection::Connecting);
    s.environments
        .iter()
        .map(|e| {
            let mut c = card(p, e, now);
            c.mine = s.me.as_ref().is_none_or(|m| m.username == e.owner);
            if stale {
                c.stale = true;
                c.action = None;
                let when = s
                    .synced_at
                    .map(|t| format!(" · {}", ago(t, now)))
                    .unwrap_or_default();
                c.summary = format!("Last known: {}{when}", e.phase);
            }
            c
        })
        .collect()
}

fn by_attention(cards: &mut [Card]) {
    cards.sort_by(|a, b| a.rank.cmp(&b.rank).then_with(|| a.name.cmp(&b.name)));
}

/// Home's cards: every place's environments, what needs the user first.
pub fn home(places: &[(PlaceConfig, PlaceState)], now: DateTime<Utc>) -> Vec<Card> {
    let mut cards: Vec<Card> = places
        .iter()
        .flat_map(|(p, s)| cards_of(p, s, now))
        .collect();
    by_attention(&mut cards);
    cards
}

/// What a place is, as the sidebar says beside its name.
pub fn kind(_: &PlaceConfig) -> &'static str {
    "server"
}

/// A place's connection as the sidebar shows it: its dot, a word when it
/// is not online, and whether that word is a warning.
pub fn connection(c: &Connection) -> (Tone, Option<&'static str>, bool) {
    match c {
        Connection::Online => (Tone::Good, None, false),
        Connection::Connecting => (Tone::Busy, Some("Connecting…"), false),
        Connection::Offline { .. } => (Tone::Bad, Some("Offline"), true),
        Connection::SignIn => (Tone::Busy, Some("Sign in"), true),
        Connection::Unsupported { .. } => (Tone::Bad, Some("Unsupported version"), true),
    }
}

/// One place in the sidebar, or on Home grouped by place.
#[derive(Debug, Clone, PartialEq)]
pub struct Group {
    pub place: String,
    pub name: String,
    pub kind: &'static str,
    pub connection: Connection,
    pub rows: Vec<Card>,
}

/// The sidebar: each place, its environments needing the user first, the
/// rest by name.
pub fn sidebar(places: &[(PlaceConfig, PlaceState)], now: DateTime<Utc>) -> Vec<Group> {
    places
        .iter()
        .map(|(p, s)| {
            let mut rows = cards_of(p, s, now);
            rows.sort_by(|a, b| {
                let (an, bn) = (a.rank.needs_you(), b.rank.needs_you());
                bn.cmp(&an)
                    .then_with(|| {
                        if an {
                            a.rank.cmp(&b.rank)
                        } else {
                            std::cmp::Ordering::Equal
                        }
                    })
                    .then_with(|| a.name.cmp(&b.name))
            });
            Group {
                place: p.id.clone(),
                name: p.name.clone(),
                kind: kind(p),
                connection: s.connection.clone(),
                rows,
            }
        })
        .collect()
}

/// Which environments the list shows: the user's own, or every one they
/// can reach (an administrator's, everyone's).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Whose {
    #[default]
    Mine,
    Everyone,
}

/// Whether any place lists environments that are not the user's, for
/// which the list offers Mine and Everyone.
pub fn has_others(groups: &[Group]) -> bool {
    groups.iter().any(|g| g.rows.iter().any(|c| !c.mine))
}

/// The list narrowed to whose environments are shown and what a search
/// names: a row matches by its task, name, owner, template or what it is
/// doing. A search leaves out the places with nothing that matches.
pub fn narrow(groups: Vec<Group>, query: &str, whose: Whose) -> Vec<Group> {
    let q = query.trim().to_lowercase();
    groups
        .into_iter()
        .filter_map(|mut g| {
            g.rows.retain(|c| {
                (whose == Whose::Everyone || c.mine)
                    && (q.is_empty()
                        || [&c.title, &c.name, &c.owner, &c.template, &c.summary]
                            .iter()
                            .any(|v| v.to_lowercase().contains(&q)))
            });
            (q.is_empty() || !g.rows.is_empty()).then_some(g)
        })
        .collect()
}

/// Home grouped by place, each place's cards by attention.
pub fn home_by_place(places: &[(PlaceConfig, PlaceState)], now: DateTime<Utc>) -> Vec<Group> {
    let mut groups = sidebar(places, now);
    for g in &mut groups {
        by_attention(&mut g.rows);
    }
    groups
}

/// The environments running with nothing to do: no agent working or
/// waiting on the user. "Suspend idle" suspends them.
pub fn idle(cards: &[Card]) -> Vec<(String, String)> {
    cards
        .iter()
        .filter(|c| c.rank == Rank::Running && !c.stale)
        .map(|c| (c.place.clone(), c.env.clone()))
        .collect()
}
