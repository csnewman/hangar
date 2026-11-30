//! A file's editor connecting again to a Code service that cannot carry
//! on from where it left off: the text the service has is the document,
//! and what changed in it meanwhile (the file changed on disk) stays.

use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use gpui::{AppContext, TestAppContext, VisualTestContext};
use hangar_app::api::Environment;
use hangar_app::place::Update;
use hangar_app::places::Places;
use hangar_app::shell::Shell;
use hangar_app::store::MemoryTokens;
use serde_json::{Value, json};
use tungstenite::Message;

const BEFORE: &str = "fn a() {\n    one();\n}\n";
const AFTER: &str = "fn a() {\n    one();\n    two();\n}\n";

/// What the service is asked, for the test to see.
#[derive(Debug)]
enum Asked {
    Open(Value),
    Push(Value),
}

/// A Code service with one project holding main.rs. The connection that
/// first opens the document has it at BEFORE and is dropped once `drop`
/// says; every later opening is the service started over, the file then
/// holding AFTER.
fn service(asked: mpsc::Sender<Asked>, drop: mpsc::Receiver<()>) -> String {
    let ln = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", ln.local_addr().unwrap());
    let drop = Arc::new(Mutex::new(drop));
    let opened = Arc::new(AtomicBool::new(false));
    thread::spawn(move || {
        for tcp in ln.incoming() {
            let (asked, drop, opened) = (asked.clone(), drop.clone(), opened.clone());
            thread::spawn(move || {
                // The app's plain requests to the server are not this
                // service's.
                let Ok(mut ws) = tungstenite::accept(tcp.unwrap()) else {
                    return;
                };
                while let Ok(Message::Binary(b)) = ws.read() {
                    let req: Value = serde_json::from_slice(&b[1..]).unwrap();
                    let (method, params) = (req["method"].as_str().unwrap(), &req["params"]);
                    let mut first = false;
                    let result = match method {
                        "hello" => json!({ "root": params["root"], "home": "/home/dev" }),
                        "workspace.get" => json!({ "folders": ["/home/dev/app"] }),
                        "doc.open" => {
                            asked.send(Asked::Open(params.clone())).unwrap();
                            first = !opened.swap(true, Ordering::SeqCst);
                            let (text, epoch) = if first { (BEFORE, "e1") } else { (AFTER, "e2") };
                            json!({
                                "doc": 1, "text": text, "epoch": epoch, "version": 0,
                                "saved": 0, "writable": true, "client": "c1",
                                "path": params["path"],
                            })
                        }
                        "doc.push" => {
                            asked.send(Asked::Push(params.clone())).unwrap();
                            Value::Null
                        }
                        _ => json!([]),
                    };
                    let reply = json!({ "id": req["id"], "result": result });
                    let mut frame = vec![b'r'];
                    frame.extend(serde_json::to_vec(&reply).unwrap());
                    if ws.send(Message::Binary(frame.into())).is_err() {
                        return;
                    }
                    if first {
                        let _ = drop.lock().unwrap().recv();
                        return;
                    }
                }
            });
        }
    });
    url
}

fn running() -> Environment {
    Environment {
        id: "e1".into(),
        short_id: "abc123".into(),
        name: "ledger-1".into(),
        owner: "alice".into(),
        template: "t".into(),
        phase: "running".into(),
        desired: "running".into(),
        worker_online: Some(true),
        editor_path: Some("/home/dev".into()),
        ports_public: Some(false),
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        ..Default::default()
    }
}

fn until(cx: &mut VisualTestContext, what: &str, ready: impl Fn(&mut VisualTestContext) -> bool) {
    let start = Instant::now();
    while !ready(cx) {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "waiting for {what}"
        );
        cx.run_until_parked();
        thread::sleep(Duration::from_millis(10));
    }
}

#[gpui::test]
fn a_change_on_disk_while_away_stays(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    cx.update(gpui_component::init);
    let (asked_tx, asked) = mpsc::channel();
    let (drop_tx, drop_rx) = mpsc::channel();
    let url = service(asked_tx, drop_rx);
    let places = cx.new(|cx| Places::offline(Arc::new(MemoryTokens::default()), cx));
    let id = places.update(cx, |p, cx| {
        let id = p.add_server(&url, "hgr_t", cx).unwrap();
        p.apply(&id, Update::Snapshot(vec![running()]), cx);
        id
    });
    let (shell, cx) = cx.add_window_view(|window, cx| Shell::new(places.clone(), window, cx));
    cx.update(|window, cx| shell.update(cx, |s, cx| s.open(&id, "e1", window, cx)));
    let tab = shell.read_with(cx, |s, _| s.active_view()).unwrap();
    cx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            t.open_file("/home/dev/app", "main.rs", window, cx)
        })
    });
    let doc = tab.read_with(cx, |t, _| t.active_file()).unwrap();
    let text =
        |cx: &mut VisualTestContext| doc.read_with(cx, |d, cx| d.text_and_caret(cx).0.to_string());
    until(cx, "the file open", |cx| text(cx) == BEFORE);
    assert!(matches!(asked.try_recv(), Ok(Asked::Open(_))));

    // The connection drops; the service starts over, the file changed.
    drop_tx.send(()).unwrap();
    let again = loop {
        cx.run_until_parked();
        match asked.recv_timeout(Duration::from_millis(10)) {
            Ok(Asked::Open(p)) => break p,
            Ok(other) => panic!("asked {other:?} before opening again"),
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(e) => panic!("{e}"),
        }
    };
    assert_eq!(again["epoch"], "e1", "opened again from where it was");
    until(cx, "the changed file shown", |cx| text(cx) == AFTER);

    // Nothing the user typed, so nothing is sent: in particular not the
    // text as it was before the change.
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(500) {
        cx.run_until_parked();
        if let Ok(Asked::Push(p)) = asked.try_recv() {
            panic!("pushed {p}");
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(text(cx), AFTER);
}
