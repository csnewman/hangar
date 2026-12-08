//! Home's cards and the sidebar's rows: what each environment's state shows,
//! and what needs the user coming first.

use chrono::{DateTime, Duration, Utc};
use hangar_app::api::{AgentSession, Environment, StartProgress, Task};
use hangar_app::model::{self, Action, LineKind, Mark, Rank, StepState, Tone, Whose};
use hangar_app::place::{Connection, PlaceConfig, PlaceState};

fn now() -> DateTime<Utc> {
    "2026-11-07T12:00:00Z".parse().unwrap()
}

fn env(name: &str, phase: &str) -> Environment {
    Environment {
        id: format!("id-{name}"),
        short_id: "abc123".into(),
        name: name.into(),
        owner: "alice".into(),
        template: "t".into(),
        phase: phase.into(),
        desired: "running".into(),
        reason: None,
        progress: None,
        worker: None,
        worker_online: Some(true),
        cpus: None,
        memory_mib: None,
        editor_path: None,
        ports_public: Some(false),
        display: None,
        image_update: None,
        web_names: vec![],
        task: None,
        agents: vec![],
        created_at: now() - Duration::days(3),
        updated_at: now() - Duration::hours(2),
        ..Default::default()
    }
}

fn agent(id: &str, state: &str, needs_you: bool, ago: i64) -> AgentSession {
    AgentSession {
        id: id.into(),
        agent: "claude".into(),
        terminal: None,
        state: state.into(),
        step: Some("Edit src/main.go".into()),
        message: Some("Claude needs your permission to use Bash".into()),
        since: now() - Duration::minutes(ago),
        needs_you,
    }
}

fn place() -> PlaceConfig {
    PlaceConfig {
        id: "p".into(),
        name: "Acme".into(),
        url: "https://hangar.acme.test".into(),
        ..Default::default()
    }
}

#[test]
fn each_state_is_a_card() {
    let mut asking = env("storefront-2", "running");
    asking.task = Some(Task {
        id: "t".into(),
        text: "Fix rounding in checkout totals".into(),
        set_by: "agent".into(),
        set_at: now(),
        done_at: None,
    });
    asking.agents = vec![
        agent("a", "asking", true, 3),
        agent("b", "working", false, 1),
    ];
    let c = model::card(&place(), &asking, now());
    assert_eq!(c.title, "Fix rounding in checkout totals");
    assert_eq!(c.subtitle, "storefront-2");
    assert!(c.agent_task);
    assert_eq!(
        (c.rank, c.tone, c.action),
        (Rank::Asking, Tone::Wait, Some(Action::Answer))
    );
    assert_eq!(c.status, "Asking · 3m");
    assert_eq!(c.lines[0].kind, LineKind::Question);
    assert_eq!(c.lines[0].text, "Claude asks: edit src/main.go?");
    assert_eq!(c.lines[1].text, "Claude needs your permission to use Bash");
    assert_eq!(c.summary, "Claude is asking: edit src/main.go? · 3m");
    assert_eq!(c.lines.last().unwrap().text, "1 more session");
    assert_eq!(c.session.as_deref(), Some("a"));

    let mut finished = env("ledger-1", "running");
    finished.agents = vec![agent("a", "finished", true, 12)];
    let c = model::card(&place(), &finished, now());
    assert_eq!(
        (c.title.as_str(), c.rank, c.action),
        ("ledger-1", Rank::Finished, Some(Action::Review))
    );
    assert_eq!(
        c.subtitle, "t",
        "without a task, the template is under its name"
    );
    assert_eq!(c.status, "Finished · 12m");

    let mut working = env("auth-1", "running");
    working.agents = vec![agent("a", "working", false, 14)];
    let c = model::card(&place(), &working, now());
    assert_eq!(
        (c.rank, c.status.as_str(), c.lines[0].text.as_str()),
        (Rank::Working, "Claude working · 14m", "Edit src/main.go")
    );
    assert_eq!(c.summary, "Claude · edit src/main.go");
    assert_eq!(c.action, None);

    // Seen, an asking session still asks, but does not need the user.
    let mut seen = env("pay-1", "running");
    seen.agents = vec![agent("a", "asking", false, 4)];
    let c = model::card(&place(), &seen, now());
    assert_eq!((c.rank, c.tone), (Rank::Working, Tone::Wait));
    assert_eq!(c.status, "Asking · 4m");
    assert!(!c.rank.needs_you());

    // Seen, a finished session is idle: the environment is just running.
    let mut idle = env("docs-1", "running");
    idle.agents = vec![agent("a", "idle", false, 30)];
    let c = model::card(&place(), &idle, now());
    assert_eq!(
        (c.rank, c.tone, c.action),
        (Rank::Running, Tone::Good, Some(Action::Suspend))
    );
    assert_eq!(c.lines[0].text, "Claude is waiting for a prompt");
    assert_eq!(
        model::card(&place(), &env("bare", "running"), now()).lines[0].text,
        "No agent running"
    );

    let mut failed = env("mobile-1", "failed");
    failed.reason = Some("No worker has room for 16 vCPUs".into());
    let c = model::card(&place(), &failed, now());
    assert_eq!(
        (c.rank, c.tone, c.lines[0].text.as_str()),
        (Rank::Failed, Tone::Bad, "No worker has room for 16 vCPUs")
    );

    let mut starting = env("search-1", "starting");
    starting.progress = Some(StartProgress {
        step: "boot".into(),
        done: None,
        total: None,
        unit: None,
        rate: None,
        sign_in: None,
    });
    assert_eq!(
        model::card(&place(), &starting, now()).lines[0].text,
        "Booting"
    );
    // Under the step, what it is doing as the worker says, and how far it
    // has got; nothing when the worker says only what the step does.
    starting.progress = Some(StartProgress {
        step: "workspace".into(),
        done: Some(1234),
        total: Some(2742),
        unit: Some("objects".into()),
        rate: None,
        sign_in: None,
    });
    starting.reason = Some("cloning git@github.com:a/b.git: receiving objects".into());
    let c = model::card(&place(), &starting, now());
    let lines: Vec<&str> = c.lines.iter().map(|l| l.text.as_str()).collect();
    assert_eq!(
        lines,
        [
            "Setting up the workspace",
            "Cloning git@github.com:a/b.git: receiving objects · 45%"
        ]
    );
    starting.progress = Some(StartProgress {
        step: "profile".into(),
        done: None,
        total: None,
        unit: None,
        rate: None,
        sign_in: None,
    });
    starting.reason = Some("syncing the profile".into());
    assert_eq!(model::card(&place(), &starting, now()).lines.len(), 1);
    let c = model::card(&place(), &env("mobile-2", "suspended"), now());
    assert_eq!(
        (c.rank, c.tone, c.action),
        (Rank::Suspended, Tone::Ring, Some(Action::Resume))
    );
    assert_eq!(c.summary, "Suspended 2h ago");
    // Running and stopped are told apart by colour, not only by the words.
    let stopped = model::card(&place(), &env("x", "stopped"), now());
    assert_eq!(stopped.tone, Tone::Idle);
    assert_eq!(stopped.action, Some(Action::Start));
    assert_eq!(
        model::card(&place(), &env("x", "stopping"), now()).status,
        "Stopping"
    );
}

#[test]
fn what_needs_you_comes_first() {
    let mut a = env("a-running", "running");
    a.agents = vec![agent("s", "idle", false, 1)];
    let b = env("b-suspended", "suspended");
    let mut c = env("c-asking", "running");
    c.agents = vec![agent("s", "asking", true, 1)];
    let mut d = env("d-finished", "running");
    d.agents = vec![agent("s", "finished", true, 1)];
    let e = env("e-failed", "failed");
    let state = PlaceState {
        connection: Connection::Online,
        environments: vec![a, b, c, d, e],
        ..Default::default()
    };
    let places = vec![(place(), state)];

    let home: Vec<String> = model::home(&places, now())
        .into_iter()
        .map(|c| c.name)
        .collect();
    assert_eq!(
        home,
        [
            "c-asking",
            "d-finished",
            "e-failed",
            "a-running",
            "b-suspended"
        ]
    );

    let groups = model::sidebar(&places, now());
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].name, "Acme");
    let rows: Vec<String> = groups[0].rows.iter().map(|c| c.name.clone()).collect();
    // Needing you, most first; then the rest by name.
    assert_eq!(
        rows,
        [
            "c-asking",
            "d-finished",
            "e-failed",
            "a-running",
            "b-suspended"
        ]
    );
}

#[test]
fn ages() {
    for (secs, want) in [
        (5, "now"),
        (125, "2m"),
        (7300, "2h"),
        (90000, "yesterday"),
        (400000, "4d"),
    ] {
        assert_eq!(model::age(now() - Duration::seconds(secs), now()), want);
    }
}

/// A place that is not online shows what was last known of it, offering
/// nothing to do.
#[test]
fn an_offline_place_is_last_known() {
    let state = PlaceState {
        connection: Connection::Offline {
            error: "refused".into(),
        },
        environments: vec![env("a", "running")],
        synced_at: Some(now() - Duration::hours(1)),
        ..Default::default()
    };
    let places = vec![(place(), state)];
    let cards = model::home(&places, now());
    assert!(cards[0].stale);
    assert_eq!(cards[0].action, None);
    assert_eq!(cards[0].summary, "Last known: running · 1h ago");
    assert!(
        model::idle(&cards).is_empty(),
        "a stale environment is not suspended"
    );
    let groups = model::sidebar(&places, now());
    assert_eq!(model::connection(&groups[0].connection).1, Some("Offline"));
}

/// A dot's ring is the machine and its centre what is in it, so a running
/// machine's agent at work, asking or done each reads apart from the
/// machine merely running, and a suspended machine from a stopped one.
#[test]
fn marks_show_the_machine_and_its_agent_apart() {
    let mark = |e: &Environment| model::card(&place(), e, now()).mark;
    let with = |state: &str, needs_you: bool| {
        let mut e = env("e", "running");
        e.agents = vec![agent("a", state, needs_you, 2)];
        mark(&e)
    };
    let on = |fill| Mark {
        ring: Tone::Good,
        fill,
    };
    assert_eq!(mark(&env("e", "running")), on(None));
    assert_eq!(with("idle", false), on(None));
    assert_eq!(with("working", false), on(Some(Tone::Busy)));
    assert_eq!(with("asking", true), on(Some(Tone::Wait)));
    assert_eq!(with("finished", true), on(Some(Tone::Good)));
    assert_eq!(mark(&env("e", "starting")), Mark::empty(Tone::Busy));
    // Suspended keeps its memory: something is in the ring.
    assert_eq!(
        mark(&env("e", "suspended")),
        Mark {
            ring: Tone::Idle,
            fill: Some(Tone::Idle)
        }
    );
    assert_eq!(mark(&env("e", "stopped")), Mark::empty(Tone::Idle));
    assert_eq!(mark(&env("e", "failed")), Mark::empty(Tone::Bad));
}

/// The SSH command, as the web UI gives it: by name for its owner, by
/// owner/name for anyone else, the port only when it is not 22.
#[test]
fn an_environment_is_reached_over_ssh() {
    let gw = |port| {
        Some(hangar_app::api::SshGateway {
            host: "hangar.example.com".into(),
            port,
            ..Default::default()
        })
    };
    let me = |name: &str, ssh| hangar_app::api::Me {
        id: "u1".into(),
        username: name.into(),
        display_name: String::new(),
        admin: false,
        ssh,
        environment_host_suffix: None,
        ..Default::default()
    };
    let dev = env("dev", "running");
    assert_eq!(
        model::ssh_command(&me("alice", gw(2222)), &dev).as_deref(),
        Some("ssh dev@hangar.example.com -p 2222")
    );
    assert_eq!(
        model::ssh_command(&me("bob", gw(22)), &dev).as_deref(),
        Some("ssh alice/dev@hangar.example.com")
    );
    assert_eq!(model::ssh_command(&me("alice", None), &dev), None);
}

/// The list shows the user's own, or everyone's, and narrows to a search
/// of task, name, owner and template; places with no match drop out of a
/// search.
#[test]
fn the_list_narrows_to_whose_and_a_search() {
    let mut mine = env("ledger-1", "running");
    mine.owner = "alice".into();
    let mut theirs = env("storefront-2", "stopped");
    theirs.owner = "bob".into();
    theirs.template = "Web app".into();
    let state = PlaceState {
        connection: Connection::Online,
        me: Some(hangar_app::api::Me {
            id: "u1".into(),
            username: "alice".into(),
            display_name: String::new(),
            admin: true,
            ssh: None,
            environment_host_suffix: None,
            ..Default::default()
        }),
        environments: vec![mine, theirs],
        ..Default::default()
    };
    let places = vec![(place(), state)];
    let names = |groups: Vec<model::Group>| -> Vec<String> {
        groups
            .into_iter()
            .flat_map(|g| g.rows.into_iter().map(|c| c.name))
            .collect()
    };
    let groups = model::sidebar(&places, now());
    assert!(model::has_others(&groups));
    assert_eq!(
        names(model::narrow(groups.clone(), "", Whose::Mine)),
        ["ledger-1"]
    );
    assert_eq!(
        names(model::narrow(groups.clone(), "", Whose::Everyone)),
        ["ledger-1", "storefront-2"]
    );
    assert_eq!(
        names(model::narrow(groups.clone(), "bob", Whose::Everyone)),
        ["storefront-2"],
        "by owner"
    );
    assert_eq!(
        names(model::narrow(groups.clone(), "web", Whose::Everyone)),
        ["storefront-2"],
        "by template"
    );
    assert!(
        model::narrow(groups.clone(), "nothing-like-it", Whose::Everyone).is_empty(),
        "a place with no match drops out"
    );
    assert_eq!(
        model::narrow(groups, "", Whose::Mine).len(),
        1,
        "a place stays when not searching"
    );
}

/// A start's steps as its tab lists them: those done, the one on and those
/// to come, the tailnet's only where the environment joins one; how far
/// the step on is through, in words; and Tailscale's login link, which the
/// card offers.
#[test]
fn a_start_in_steps() {
    let mut e = env("web-3", "starting");
    let states = |e: &Environment| -> Vec<(&'static str, StepState)> {
        model::start_steps(e)
            .into_iter()
            .map(|s| (s.label, s.state))
            .collect()
    };
    // Before a worker has it, every step is to come.
    assert!(states(&e).iter().all(|(_, s)| *s == StepState::Later));
    assert!(!states(&e).iter().any(|(l, _)| *l == "Join tailnet"));

    e.tailscale = Some(Default::default());
    e.reason = Some("waiting for you to sign in to Tailscale".into());
    e.progress = Some(StartProgress {
        step: "tailscale".into(),
        done: None,
        total: None,
        unit: None,
        rate: None,
        sign_in: Some("https://login.tailscale.com/a/abc".into()),
    });
    let s = states(&e);
    assert_eq!(s.len(), 9);
    assert_eq!(s[7], ("Join tailnet", StepState::Now));
    assert!(s[..7].iter().all(|(_, s)| *s == StepState::Done));
    assert_eq!(s[8], ("Set up workspace", StepState::Later));
    assert_eq!(
        model::start_reason(&e).as_deref(),
        Some("Waiting for you to sign in to Tailscale")
    );
    assert_eq!(model::start_amount(&e), None, "nothing to measure");
    let c = model::card(&place(), &e, now());
    assert_eq!(c.action, Some(Action::SignIn));
    assert_eq!(
        c.sign_in.as_deref(),
        Some("https://login.tailscale.com/a/abc")
    );
    assert_eq!(c.lines[0].text, "Joining the tailnet");

    // A download: its bytes, its rate and the time left.
    let mut d = env("docs-2", "starting");
    d.progress = Some(StartProgress {
        step: "download".into(),
        done: Some(870_000_000),
        total: Some(1_400_000_000),
        unit: Some("bytes".into()),
        rate: Some(12_500_000.),
        sign_in: None,
    });
    let (f, words) = model::start_amount(&d).unwrap();
    assert!((f - 0.621).abs() < 0.001);
    assert_eq!(words, "870 MB of 1.4 GB · 12.5 MB/s · 42 s left");
    let c = model::card(&place(), &d, now());
    assert_eq!((c.action, c.progress.is_some()), (None, true));

    // A clone: its objects, with their thousands apart.
    d.progress = Some(StartProgress {
        step: "workspace".into(),
        done: Some(1234),
        total: Some(2742),
        unit: Some("objects".into()),
        rate: Some(200.),
        sign_in: None,
    });
    assert_eq!(
        model::start_amount(&d).unwrap().1,
        "1,234 of 2,742 objects · 8 s left"
    );

    // A resume's boot is resuming.
    let mut r = env("api-7", "starting");
    r.reason = Some("resuming".into());
    r.progress = Some(StartProgress {
        step: "boot".into(),
        done: None,
        total: None,
        unit: None,
        rate: None,
        sign_in: None,
    });
    assert!(states(&r).contains(&("Resume", StepState::Now)));
}
