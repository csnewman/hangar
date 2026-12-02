//! The Project window with two projects holding files of the same name: a
//! double-click opens the file of the project clicked in, and the file
//! opened is selected in the project holding it, the innermost when one
//! project is inside another.

use std::net::TcpListener;
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use gpui::{AppContext, Modifiers, TestAppContext, VisualTestContext, point, px};
use gpui_component::Root;
use hangar_app::places::Places;
use hangar_app::project::{OpenFile, ProjectView};
use hangar_app::store::MemoryTokens;
use hangar_app::workspace::Workspace;
use serde_json::{Value, json};
use tungstenite::Message;

/// A Code service whose workspace is the folders given, each holding
/// README.md, and a folder holding another its folder.
fn service(folders: &'static [&'static str]) -> String {
    let ln = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", ln.local_addr().unwrap());
    thread::spawn(move || {
        for tcp in ln.incoming() {
            thread::spawn(move || {
                let mut ws = tungstenite::accept(tcp.unwrap()).unwrap();
                // The folder the connection is in, as its hello says.
                let mut root = String::new();
                while let Ok(Message::Binary(b)) = ws.read() {
                    let req: Value = serde_json::from_slice(&b[1..]).unwrap();
                    let (method, params) = (req["method"].as_str().unwrap(), &req["params"]);
                    let result = match method {
                        "hello" => {
                            root = params["root"].as_str().unwrap_or_default().to_string();
                            json!({ "root": params["root"], "home": "/home/dev" })
                        }
                        "workspace.get" => json!({ "folders": folders }),
                        "fs.list" => {
                            let path = params["path"].as_str().unwrap_or_default();
                            let dir = match path {
                                "" => root.clone(),
                                p if p.starts_with('/') => p.to_string(),
                                p => format!("{root}/{p}"),
                            };
                            let mut entries: Vec<Value> = folders
                                .iter()
                                .filter_map(|f| f.strip_prefix(&format!("{dir}/")))
                                .filter(|rest| !rest.contains('/'))
                                .map(|name| json!({ "name": name, "dir": true, "size": 0 }))
                                .collect();
                            if folders.contains(&dir.as_str()) {
                                entries
                                    .push(json!({ "name": "README.md", "dir": false, "size": 10 }));
                            }
                            Value::Array(entries)
                        }
                        "git.status" => json!({ "repo": false, "changes": [], "repos": [] }),
                        _ => Value::Null,
                    };
                    let mut frame = vec![b'r'];
                    frame.extend(
                        serde_json::to_vec(&json!({ "id": req["id"], "result": result })).unwrap(),
                    );
                    if ws.send(Message::binary(frame)).is_err() {
                        return;
                    }
                }
            });
        }
    });
    url
}

fn until(cx: &mut VisualTestContext, what: &str, ready: impl Fn(&mut VisualTestContext) -> bool) {
    let start = Instant::now();
    while !ready(cx) {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "waiting for {what}"
        );
        cx.run_until_parked();
        thread::sleep(Duration::from_millis(10));
    }
}

/// The Project window on a service with the folders given, and what it
/// asks the editor to open.
fn tree<'a>(
    cx: &'a mut TestAppContext,
    folders: &'static [&'static str],
) -> (
    &'a mut VisualTestContext,
    gpui::Entity<ProjectView>,
    mpsc::Receiver<OpenFile>,
) {
    cx.executor().allow_parking();
    cx.update(gpui_component::init);
    let url = service(folders);
    let places = cx.new(|cx| Places::offline(Arc::new(MemoryTokens::default()), cx));
    let id = places.update(cx, |p, cx| p.add_server(&url, "hgr_t", cx).unwrap());
    let (opened_tx, opened) = mpsc::channel();
    let mut tree = None;
    let (_, cx) = cx.add_window_view(|window, cx| {
        let ws = cx.new(|cx| Workspace::new(places.clone(), &id, "e1", "/home/dev", cx));
        let view = cx.new(|cx| ProjectView::new(ws, cx));
        cx.subscribe(&view, move |_, _, e: &OpenFile, _| {
            opened_tx.send(e.clone()).unwrap();
        })
        .detach();
        tree = Some(view.clone());
        Root::new(view, window, cx)
    });
    (cx, tree.unwrap(), opened)
}

/// Double-clicks at a point, as the system says two clicks.
fn double_click(cx: &mut VisualTestContext, at: gpui::Point<gpui::Pixels>) {
    cx.simulate_click(at, Modifiers::none());
    cx.simulate_event(gpui::MouseDownEvent {
        position: at,
        modifiers: Modifiers::none(),
        button: gpui::MouseButton::Left,
        click_count: 2,
        first_mouse: false,
    });
    cx.simulate_event(gpui::MouseUpEvent {
        position: at,
        modifiers: Modifiers::none(),
        button: gpui::MouseButton::Left,
        click_count: 2,
    });
    cx.run_until_parked();
}

/// The rows chosen, as (project, path).
fn chosen(cx: &mut VisualTestContext, tree: &gpui::Entity<ProjectView>) -> Vec<(String, String)> {
    tree.read_with(cx, |t, _| {
        t.chosen()
            .into_iter()
            .map(|s| (s.root.unwrap_or_default(), s.path))
            .collect()
    })
}

#[gpui::test]
fn a_double_click_opens_the_file_of_the_project_clicked_in(cx: &mut TestAppContext) {
    let (cx, tree, opened) = tree(cx, &["/home/dev/a", "/home/dev/b"]);
    // Both projects' rows are named tree-row-README.md: the second's is the
    // row under its project's.
    until(cx, "both projects' README.md", |cx| {
        let (Some(a), Some(b)) = (
            cx.debug_bounds("project-row-/home/dev/a"),
            cx.debug_bounds("project-row-/home/dev/b"),
        ) else {
            return false;
        };
        b.origin.y - a.origin.y > px(30.)
    });
    let b = cx.debug_bounds("project-row-/home/dev/b").unwrap();
    double_click(
        cx,
        point(b.origin.x + px(60.), b.origin.y + b.size.height + px(10.)),
    );
    let open = opened.try_recv().expect("a double-click opens the file");
    assert_eq!(
        open,
        OpenFile {
            root: "/home/dev/b".into(),
            path: "README.md".into(),
        }
    );
    // The editor shows it, and has the tree select it.
    tree.update(cx, |t, cx| t.reveal("/home/dev/b/README.md", cx));
    assert_eq!(
        chosen(cx, &tree),
        [("/home/dev/b".into(), "README.md".into())]
    );
}

#[gpui::test]
fn a_file_opened_is_selected_where_it_was_clicked_else_in_its_innermost_project(
    cx: &mut TestAppContext,
) {
    // The editor folder, and a repository in it, as an older environment's
    // workspace has them.
    let (cx, tree, opened) = tree(cx, &["/home/dev", "/home/dev/b"]);
    until(cx, "both projects' README.md", |cx| {
        let (Some(a), Some(b)) = (
            cx.debug_bounds("project-row-/home/dev"),
            cx.debug_bounds("project-row-/home/dev/b"),
        ) else {
            return false;
        };
        b.origin.y - a.origin.y > px(50.)
    });
    let b = cx.debug_bounds("project-row-/home/dev/b").unwrap();
    double_click(
        cx,
        point(b.origin.x + px(60.), b.origin.y + b.size.height + px(10.)),
    );
    let open = opened.try_recv().expect("a double-click opens the file");
    assert_eq!(open.root, "/home/dev/b");
    tree.update(cx, |t, cx| t.reveal("/home/dev/b/README.md", cx));
    assert_eq!(
        chosen(cx, &tree),
        [("/home/dev/b".into(), "README.md".into())],
        "the row clicked stays selected"
    );

    // Opened from elsewhere, it is selected in the project nearest it.
    tree.update(cx, |t, cx| t.reveal("/home/dev/README.md", cx));
    tree.update(cx, |t, cx| t.reveal("/home/dev/b/README.md", cx));
    assert_eq!(
        chosen(cx, &tree),
        [("/home/dev/b".into(), "README.md".into())]
    );

    // The same file clicked in the outer project stays selected there.
    let a = cx.debug_bounds("project-row-/home/dev").unwrap();
    tree.update(cx, |t, cx| t.reveal("/home/dev/README.md", cx));
    cx.run_until_parked();
    // The outer project's rows: b, then README.md; b opened shows its own.
    cx.simulate_click(
        point(a.origin.x + px(60.), a.origin.y + a.size.height + px(10.)),
        Modifiers::none(),
    );
    until(cx, "b opened in the outer project", |cx| {
        cx.debug_bounds("tree-row-b/README.md").is_some()
    });
    let _ = opened.try_iter().count();
    let readme_in_b = point(a.origin.x + px(60.), a.origin.y + a.size.height + px(30.));
    double_click(cx, readme_in_b);
    let open = opened.try_recv().expect("a double-click opens the file");
    assert_eq!(
        open,
        OpenFile {
            root: "/home/dev".into(),
            path: "b/README.md".into(),
        }
    );
    tree.update(cx, |t, cx| t.reveal("/home/dev/b/README.md", cx));
    assert_eq!(
        chosen(cx, &tree),
        [("/home/dev".into(), "b/README.md".into())],
        "the row clicked stays selected"
    );
}
