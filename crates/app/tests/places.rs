//! A server place: its event stream read, the connection kept against a
//! server (a small one here, speaking just enough HTTP), and what is known
//! of it kept on disk.

use std::io::{BufRead, BufReader, Cursor, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use hangar_app::api::{Client, Event, Events};
use hangar_app::place::{self, Connection, PlaceState, Update};

fn env_json(id: &str, name: &str, phase: &str) -> String {
    format!(
        r#"{{"id":"{id}","short_id":"abc123","name":"{name}","owner":"alice","owner_id":"u1","template":"t","phase":"{phase}","desired":"running","created_at":"2026-11-07T10:00:00Z","updated_at":"2026-11-07T10:00:00Z","task":{{"id":"t1","text":"Fix rounding","set_by":"agent","set_at":"2026-11-07T10:00:00Z"}},"agents":[{{"id":"s1","agent":"claude","state":"asking","message":"May I?","since":"2026-11-07T10:01:00Z","needs_you":true}}],"later_field":{{"x":1}}}}"#
    )
}

#[test]
fn the_stream_is_read_as_events() {
    let stream = format!(
        ": ping\n\nevent: environment\ndata: {}\n\nevent: novel\ndata: {{}}\n\nevent: removed\r\ndata: {{\"id\":\"gone\"}}\r\n\r\nevent: synced\ndata: {{}}\n\n",
        env_json("e1", "dev", "running")
    );
    let events: Vec<Event> = Events::new(Cursor::new(stream))
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(events.len(), 3, "{events:?}");
    let Event::Environment(e) = &events[0] else {
        panic!("{:?}", events[0])
    };
    assert_eq!(e.task.as_ref().unwrap().text, "Fix rounding");
    assert!(e.agents[0].needs_you);
    assert_eq!(events[1], Event::Removed("gone".into()));
    assert_eq!(events[2], Event::Synced(Vec::new()));
}

/// Each event's ID is kept, to come back with, and a resumed stream's
/// synced names every environment there is: those known and unchanged are
/// kept, those changed replaced, and those not named dropped.
#[test]
fn a_resumed_stream_keeps_what_is_unchanged() {
    let stream = format!(
        "id: p:5:5:\nevent: environment\ndata: {}\n\nid: p:6:6:\nevent: synced\ndata: {{\"ids\":[\"e1\",\"e2\"]}}\n\n",
        env_json("e2", "web", "stopped")
    );
    let mut events = Events::new(Cursor::new(stream));
    let first = events.next().unwrap().unwrap();
    assert_eq!(events.last_id(), Some("p:5:5:"));
    assert_eq!(
        events.next().unwrap().unwrap(),
        Event::Synced(vec!["e1".into(), "e2".into()])
    );
    assert_eq!(events.last_id(), Some("p:6:6:"));
    let Event::Environment(changed) = first else {
        panic!("{first:?}")
    };

    let known = |id: &str, name: &str| -> hangar_app::api::Environment {
        serde_json::from_str(&env_json(id, name, "running")).unwrap()
    };
    let mut st = PlaceState::default();
    st.apply(Update::Snapshot(vec![
        known("e1", "dev"),
        known("e2", "web"),
        known("e3", "old"),
    ]));
    st.apply(Update::Resumed {
        changed: vec![*changed],
        ids: vec!["e1".into(), "e2".into()],
    });
    let names: Vec<(&str, &str)> = st
        .environments
        .iter()
        .map(|e| (e.id.as_str(), e.phase.as_str()))
        .collect();
    assert_eq!(names, [("e1", "running"), ("e2", "stopped")]);
}

/// A server for one test: answers each request with what reply says, and
/// keeps an event stream open until the test ends.
fn serve(reply: impl Fn(&str, &str, &mut TcpStream) + Send + Sync + 'static) -> String {
    let ln = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = ln.local_addr().unwrap();
    let reply = std::sync::Arc::new(reply);
    thread::spawn(move || {
        for conn in ln.incoming() {
            let Ok(mut conn) = conn else { return };
            let reply = reply.clone();
            thread::spawn(move || {
                let mut r = BufReader::new(conn.try_clone().unwrap());
                loop {
                    let mut first = String::new();
                    if r.read_line(&mut first).unwrap_or(0) == 0 {
                        return;
                    }
                    let mut auth = String::new();
                    loop {
                        let mut h = String::new();
                        r.read_line(&mut h).unwrap();
                        if h.trim().is_empty() {
                            break;
                        }
                        if let Some(v) = h
                            .strip_prefix("Authorization: ")
                            .or(h.strip_prefix("authorization: "))
                        {
                            auth = v.trim().to_string();
                        }
                    }
                    let path = first.split(' ').nth(1).unwrap_or("").to_string();
                    reply(&path, &auth, &mut conn);
                }
            });
        }
    });
    format!("http://{addr}")
}

fn json(conn: &mut TcpStream, status: &str, body: &str) {
    write!(
        conn,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
}

#[test]
fn a_place_connects_and_follows_changes() {
    let url = serve(|path, auth, conn| {
        if auth != "Bearer hgr_good" && path != "/api/v1/version" {
            return json(conn, "401 Unauthorized", r#"{"error":"not signed in"}"#);
        }
        match path {
            "/api/v1/version" => json(conn, "200 OK", r#"{"versions":["v1"],"server":"test"}"#),
            "/api/v1/me" => json(
                conn,
                "200 OK",
                r#"{"id":"u1","username":"alice","display_name":"Alice","admin":false}"#,
            ),
            "/api/v1/events" => {
                write!(conn, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n").unwrap();
                write!(
                    conn,
                    "event: environment\ndata: {}\n\nevent: environment\ndata: {}\n\nevent: synced\ndata: {{}}\n\n",
                    env_json("e1", "dev", "running"),
                    env_json("e2", "docs", "stopped")
                )
                .unwrap();
                thread::sleep(Duration::from_millis(200));
                write!(conn, "event: removed\ndata: {{\"id\":\"e2\"}}\n\n").unwrap();
                write!(
                    conn,
                    "event: environment\ndata: {}\n\n",
                    env_json("e1", "dev", "suspended")
                )
                .unwrap();
                thread::sleep(Duration::from_secs(10));
            }
            _ => json(conn, "404 Not Found", r#"{"error":"no"}"#),
        }
    });

    let (tx, rx) = mpsc::channel();
    let _c = place::connect(Client::new(&url, "hgr_good"), move |u| tx.send(u).is_ok());
    let mut state = PlaceState::default();
    let mut seen = Vec::new();
    while !(state.environments.len() == 1 && state.environments[0].phase == "suspended") {
        let u = rx.recv_timeout(Duration::from_secs(5)).expect("an update");
        seen.push(format!("{u:?}").chars().take(40).collect::<String>());
        state.apply(u);
    }
    assert_eq!(state.connection, Connection::Online);
    assert_eq!(state.me.as_ref().unwrap().username, "alice");
    assert!(seen[0].starts_with("Connection(Connecting"), "{seen:?}");
    assert!(seen.iter().any(|s| s.starts_with("Snapshot")), "{seen:?}");

    // What is known is kept, and read back without its connection.
    let dir = tempdir();
    state.save(&dir, "server/one").unwrap();
    let back = PlaceState::load(&dir, "server/one").unwrap();
    assert_eq!(back.environments, state.environments);
    assert_eq!(back.connection, Connection::Connecting);

    // A token the server refuses asks for a sign-in, and stops trying.
    let (tx, rx) = mpsc::channel();
    let _c = place::connect(Client::new(&url, "hgr_bad"), move |u| tx.send(u).is_ok());
    let mut last = None;
    while let Ok(u) = rx.recv_timeout(Duration::from_secs(2)) {
        last = Some(u);
    }
    assert_eq!(last, Some(Update::Connection(Connection::SignIn)));
}

#[test]
fn an_unreachable_place_is_offline_and_retried() {
    // A port nothing listens on.
    let url = {
        let ln = TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", ln.local_addr().unwrap())
    };
    let (tx, rx) = mpsc::channel();
    let _c = place::connect(Client::new(&url, "hgr_x"), move |u| tx.send(u).is_ok());
    let mut offline = 0;
    let mut connecting = 0;
    while let Ok(u) = rx.recv_timeout(Duration::from_secs(3)) {
        match u {
            Update::Connection(Connection::Offline { .. }) => offline += 1,
            Update::Connection(Connection::Connecting) => connecting += 1,
            u => panic!("{u:?}"),
        }
        if offline == 2 {
            break;
        }
    }
    assert_eq!((offline, connecting), (2, 2));
}

fn tempdir() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("hangar-app-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Reset and Delete reach the environment's own paths; a refusal is an
/// error with the server's words.
#[test]
fn an_environment_is_reset_and_deleted() {
    let (seen_tx, seen) = mpsc::channel();
    let url = serve(move |path, _, conn| {
        seen_tx.send(path.to_string()).unwrap();
        match path {
            "/api/v1/environments/e1/reset" => {
                json(conn, "200 OK", &env_json("e1", "dev", "stopped"))
            }
            "/api/v1/environments/e1" => {
                write!(conn, "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n").unwrap()
            }
            _ => json(conn, "404 Not Found", r#"{"error":"no such environment"}"#),
        }
    });
    let c = Client::new(&url, "hgr_good");
    assert_eq!(c.reset("e1").unwrap().id, "e1");
    c.delete("e1").unwrap();
    let err = c.delete("e2").unwrap_err().to_string();
    assert!(err.contains("no such environment"), "{err}");
    let paths: Vec<String> = seen.try_iter().collect();
    assert_eq!(
        paths,
        [
            "/api/v1/environments/e1/reset",
            "/api/v1/environments/e1",
            "/api/v1/environments/e2"
        ]
    );
}

/// A Hangar the app made has an update once the latest release is
/// another than the one its server says it runs, the same commit
/// shortened being none; a server the app did not make has none.
#[gpui::test]
fn a_hangar_running_another_release_has_an_update(cx: &mut gpui::TestAppContext) {
    use gpui::AppContext;
    use hangar_app::place::{PlaceConfig, ProxmoxPlace};
    use hangar_app::places::Places;
    use hangar_app::store::MemoryTokens;

    let places = cx.new(|cx| Places::offline(std::sync::Arc::new(MemoryTokens::default()), cx));
    places.update(cx, |p, cx| {
        let place = |id: &str, made: bool| PlaceConfig {
            id: id.into(),
            name: id.into(),
            url: format!("https://{id}.example.com"),
            proxmox: made.then(ProxmoxPlace::default),
            ..Default::default()
        };
        p.add_for_run(place("made", true), cx);
        p.add_for_run(place("server", false), cx);
        p.learnt_release("fedcba9876543210".into(), cx);
        assert_eq!(p.update_for("made"), None, "nothing known of what it runs");

        for id in ["made", "server"] {
            p.apply(
                id,
                Update::Server("hangar-server 0123456789abcdef".into()),
                cx,
            );
        }
        assert_eq!(p.update_for("made").as_deref(), Some("fedcba9876543210"));
        assert_eq!(
            p.update_for("server"),
            None,
            "a server the app did not make"
        );

        p.learnt_release("0123456789ab".into(), cx);
        assert_eq!(p.update_for("made"), None, "the release it runs, shortened");
    });
}
