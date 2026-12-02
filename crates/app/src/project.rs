//! The Project tool window: the environment's projects (its workspace
//! file's folders), each a tree of its files with what git says of them, or
//! the whole machine's files, through the environment's Workspace, and
//! reloaded as the service says its files and repositories change.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable, FontWeight, IntoElement, KeyBinding,
    ParentElement, Render, SharedString, Styled, Window, actions, div, prelude::*, px, svg,
};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::menu::{ContextMenuExt, PopupMenu, PopupMenuItem};
use gpui_component::{Icon, Sizable, WindowExt, h_flex, v_flex};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::diff::{Other, ShowDiff, Spec};

use crate::assets;
use crate::code::Code;
use crate::find::Scope as FindScope;
use crate::palette::{self, Palette};
use crate::treeops::{self, Taken, Target};
use crate::workspace::{Event, PRIMARY, State, Workspace};

/// What the window shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// The environment's projects.
    Projects,
    /// The machine's files, from /.
    Filesystem,
}

/// A file or folder as the service lists it.
#[derive(Debug, Clone, Deserialize)]
pub struct Entry {
    pub name: String,
    pub dir: bool,
    #[serde(default)]
    pub ignored: bool,
    #[serde(default)]
    pub link: bool,
    #[serde(default)]
    pub exec: bool,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub readonly: bool,
}

/// The folders listed so far, and those open.
#[derive(Default)]
struct Tree {
    /// Each listed folder's entries, folders first, by its path: relative
    /// to a project, or absolute for the machine.
    children: HashMap<String, Vec<Entry>>,
    expanded: HashSet<String>,
    errors: HashMap<String, String>,
}

struct Project {
    root: String,
    tree: Tree,
    /// Each changed file's mark, by its path from the root: M, A, D or !.
    git: HashMap<String, char>,
    /// The git repositories in it, by their paths from its root ("" for
    /// the root's own).
    repos: Vec<String>,
    /// Its repository's branch, with how far it is ahead and behind.
    branch: Option<String>,
    /// Why its folder cannot be listed, as the web's Workspace marks a
    /// folder that does not exist.
    missing: Option<String>,
    open: bool,
}

/// Asks for a file to be opened in the editor: its project's root (or /
/// for the machine's), and its path from there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenFile {
    pub root: String,
    pub path: String,
}

/// Asks for a file to be opened a way chosen, as Open With does.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenWith {
    pub root: String,
    pub path: String,
    pub way: crate::viewer::View,
}

impl gpui::EventEmitter<OpenWith> for ProjectView {}

impl gpui::EventEmitter<OpenFile> for ProjectView {}
impl gpui::EventEmitter<crate::diff::ShowDiff> for ProjectView {}

/// Asks for a file to be compared with the file shown in the editor: its
/// folder's root (a project's, or /) and its absolute path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompareWithEditor {
    pub root: String,
    pub abs: String,
}

impl gpui::EventEmitter<CompareWithEditor> for ProjectView {}

/// Asks for a file's history in the Git window: its project's root and its
/// path from there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShowHistory {
    pub root: String,
    pub path: String,
}

impl gpui::EventEmitter<ShowHistory> for ProjectView {}

/// A file or folder dragged in the tree: dropped on a folder (or a file
/// in it) it is moved there, or copied with Option held.
#[derive(Clone)]
pub struct DraggedEntry(pub Target);

impl Render for DraggedEntry {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette::of(cx);
        div()
            .px(px(10.))
            .py(px(4.))
            .rounded(px(4.))
            .bg(p.surface)
            .border_1()
            .border_color(p.border_strong)
            .shadow_md()
            .text_size(px(12.))
            .text_color(p.text)
            .child(self.0.name().to_string())
    }
}

/// Whether a click adds a row to those chosen, or takes it away: ⌘ on a
/// Mac, Ctrl elsewhere.
fn toggles(m: gpui::Modifiers) -> bool {
    if cfg!(target_os = "macos") {
        m.platform
    } else {
        m.control
    }
}

/// Whether something may be dropped in a folder: not in the folder it is
/// in, nor in itself or a folder within it.
pub fn may_drop(from: &str, dir: bool, into: &str) -> bool {
    let parent = from
        .rsplit_once('/')
        .map_or("/", |(p, _)| if p.is_empty() { "/" } else { p });
    into != parent && !(dir && (into == from || into.starts_with(&format!("{from}/"))))
}

/// Asks for a file to be opened annotated with git blame: its project's
/// root and its path from there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Annotate {
    pub root: String,
    pub path: String,
}

impl gpui::EventEmitter<Annotate> for ProjectView {}

/// Asks for a terminal session in a folder, by its absolute path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenInTerminal(pub String);

impl gpui::EventEmitter<OpenInTerminal> for ProjectView {}

/// Asks for Find in Files on a folder, or Replace in Files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindIn {
    pub scope: FindScope,
    pub replace: bool,
}

impl gpui::EventEmitter<FindIn> for ProjectView {}

/// Asks for a file to be selected in the Project window, by its absolute
/// path: Select in Project from another window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reveal {
    pub abs: String,
}

/// Asks for a file or folder to be shown in the Filesystem window, by its
/// absolute path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShowInFilesystem(pub String);

impl gpui::EventEmitter<ShowInFilesystem> for ProjectView {}

/// Asks for the keyboard to go back to the editor: Escape in the tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Leave;

impl gpui::EventEmitter<Leave> for ProjectView {}

actions!(
    project_tree,
    [
        SelectUp,
        SelectDown,
        ExtendUp,
        ExtendDown,
        SelectFirst,
        SelectLast,
        PageUp,
        PageDown,
        Expand,
        Collapse,
        Open,
        Delete,
        Rename,
        MoveTo,
        CopyTo,
        New,
        Copy,
        Cut,
        Paste,
        CopyPath,
        Escape,
    ]
);

/// The tree's keys, as IntelliJ's Project view has them, while it has the
/// keyboard.
pub fn bind_keys(cx: &mut App) {
    let ctx = Some("ProjectTree");
    // Delete, New, Copy, Cut, Paste, Copy Path.
    #[cfg(target_os = "macos")]
    let keys = [
        "cmd-backspace",
        "cmd-n",
        "cmd-c",
        "cmd-x",
        "cmd-v",
        "cmd-shift-c",
    ];
    #[cfg(not(target_os = "macos"))]
    let keys = [
        "delete",
        "ctrl-n",
        "ctrl-c",
        "ctrl-x",
        "ctrl-v",
        "ctrl-shift-c",
    ];
    #[cfg(target_os = "macos")]
    let undo = ["cmd-z", "cmd-shift-z"];
    #[cfg(not(target_os = "macos"))]
    let undo = ["ctrl-z", "ctrl-shift-z"];
    cx.bind_keys([
        KeyBinding::new("up", SelectUp, ctx),
        KeyBinding::new("down", SelectDown, ctx),
        KeyBinding::new("shift-up", ExtendUp, ctx),
        KeyBinding::new("shift-down", ExtendDown, ctx),
        KeyBinding::new("home", SelectFirst, ctx),
        KeyBinding::new("end", SelectLast, ctx),
        KeyBinding::new("pageup", PageUp, ctx),
        KeyBinding::new("pagedown", PageDown, ctx),
        KeyBinding::new("right", Expand, ctx),
        KeyBinding::new("left", Collapse, ctx),
        KeyBinding::new("enter", Open, ctx),
        KeyBinding::new("delete", Delete, ctx),
        KeyBinding::new(keys[0], Delete, ctx),
        KeyBinding::new("shift-f6", Rename, ctx),
        KeyBinding::new("f6", MoveTo, ctx),
        KeyBinding::new("f5", CopyTo, ctx),
        KeyBinding::new(keys[1], New, ctx),
        KeyBinding::new(keys[2], Copy, ctx),
        KeyBinding::new(keys[3], Cut, ctx),
        KeyBinding::new(keys[4], Paste, ctx),
        KeyBinding::new(keys[5], CopyPath, ctx),
        // Undo and redo of what the tree did to files, as IntelliJ's.
        KeyBinding::new(undo[0], gpui_component::input::Undo, ctx),
        KeyBinding::new(undo[1], gpui_component::input::Redo, ctx),
        KeyBinding::new("escape", Escape, ctx),
    ]);
}

/// A row as the keys move over it: what selecting it selects, and whether
/// it is a folder (a project's own row among them) and open.
#[derive(Debug, Clone)]
struct Visible {
    sel: Selection,
    project: Option<usize>,
    depth: usize,
    dir: bool,
    open: bool,
}

/// What a click in the tree selects: a project's file (by the project's
/// root and its path) or the machine's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    pub root: Option<String>,
    pub path: String,
}

pub struct ProjectView {
    workspace: Entity<Workspace>,
    projects: Vec<Project>,
    scope: Scope,
    machine: Tree,
    /// The folder the Filesystem window shows from: / until the home
    /// folder is known, then that, unless another has been chosen.
    machine_root: String,
    root_chosen: bool,
    /// Its path field, made when first drawn, and the folders pinned to
    /// its places (the Code settings' places, shared with the web).
    path_field: Option<(Entity<InputState>, gpui::Subscription)>,
    pinned: Vec<String>,
    selected: Option<Selection>,
    /// The other rows chosen with it, by ⌘-click or ⇧-click, and where a
    /// ⇧-click's range starts.
    also: Vec<Selection>,
    anchor: Option<Selection>,
    /// The tree's scroll, and whether the row selected is still to be
    /// scrolled into view, once it is there.
    scroll: gpui::ScrollHandle,
    reveal: Rc<Cell<bool>>,
    /// What Cut or Copy took, to paste.
    taken: Option<Taken>,
    shown: Shown,
    focus: FocusHandle,
    /// New's list as ⌘N opens it, under the row selected, whose bounds
    /// were last laid out here.
    new_menu: Option<(Entity<PopupMenu>, gpui::Subscription)>,
    new_unmarked: bool,
    /// A name being typed into the tree.
    naming: Option<Naming>,
    selected_at: Rc<Cell<Option<gpui::Bounds<gpui::Pixels>>>>,
    _sub: gpui::Subscription,
}

impl Focusable for ProjectView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl ProjectView {
    /// Shows the workspace's projects, as it connects to them.
    pub fn new(workspace: Entity<Workspace>, cx: &mut Context<Self>) -> Self {
        // Its state (reconnecting, the wait before the next dial) is drawn
        // here.
        cx.observe(&workspace, |_, _, cx| cx.notify()).detach();
        let sub = cx.subscribe(&workspace, |v, _, e: &Event, cx| v.heard(e, cx));
        let mut view = ProjectView {
            workspace,
            projects: vec![],
            scope: Scope::Projects,
            machine: Tree::default(),
            machine_root: "/".into(),
            root_chosen: false,
            path_field: None,
            pinned: vec![],
            selected: None,
            scroll: gpui::ScrollHandle::new(),
            reveal: Rc::new(Cell::new(false)),
            taken: None,
            also: vec![],
            anchor: None,
            shown: Shown::of(cx),
            focus: cx.focus_handle(),
            new_menu: None,
            new_unmarked: false,
            naming: None,
            selected_at: Rc::new(Cell::new(None)),
            _sub: sub,
        };
        view.sync(cx);
        view
    }

    /// Opens New's list under the row selected, as IntelliJ's ⌘N does in
    /// its Project view, its first item marked for Enter.
    fn open_new(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(t) = self.selected_target(cx) else {
            return;
        };
        let (view, focus) = (cx.entity().downgrade(), self.focus.clone());
        let menu = PopupMenu::build(window, cx, move |menu, _, cx| {
            crate::ui::modal(cx);
            new_items(menu.action_context(focus), &t, &view)
        });
        window.focus(&menu.focus_handle(cx), cx);
        self.new_unmarked = true;
        let sub = cx.subscribe(&menu, |v, _, _: &gpui::DismissEvent, cx| {
            v.new_menu = None;
            cx.notify();
        });
        self.new_menu = Some((menu, sub));
        cx.notify();
    }

    /// The machine's files alone, from the home folder: the Filesystem
    /// tool window.
    pub fn machine(workspace: Entity<Workspace>, cx: &mut Context<Self>) -> Self {
        let mut view = ProjectView::new(workspace, cx);
        view.go_home(cx);
        view.set_scope(Scope::Filesystem, cx);
        view.read_pinned(cx);
        view
    }

    /// The folder the Filesystem window shows from.
    pub fn machine_at(&self) -> String {
        self.machine_root.clone()
    }

    /// Starts at the home folder once it is known, unless another folder
    /// has been chosen.
    fn go_home(&mut self, cx: &mut Context<Self>) {
        if self.root_chosen {
            return;
        }
        if let Some(home) = self.workspace.read(cx).home() {
            self.machine_root = home.to_string();
        }
    }

    /// Shows the machine's files from a folder.
    pub fn show_here(&mut self, dir: &str, window: Option<&mut Window>, cx: &mut Context<Self>) {
        let dir = match dir.trim_end_matches('/') {
            "" => "/".to_string(),
            d => d.to_string(),
        };
        if !self.machine.children.contains_key(&dir) {
            self.load_machine(&dir, cx);
        }
        if let (Some((field, _)), Some(window)) = (&self.path_field, window) {
            let shown = dir.clone();
            field.update(cx, |f, cx| f.set_value(shown, window, cx));
        }
        self.machine_root = dir;
        self.root_chosen = true;
        self.selected = None;
        cx.notify();
    }

    /// Reads every folder listed again: the Filesystem window is not
    /// watched beyond the folders the service tells of.
    pub fn reload_machine(&mut self, cx: &mut Context<Self>) {
        let dirs: Vec<String> = self.machine.children.keys().cloned().collect();
        for d in dirs {
            self.load_machine(&d, cx);
        }
    }

    /// The folders pinned to the Filesystem window's places, read from the
    /// Code settings.
    fn read_pinned(&mut self, cx: &mut Context<Self>) {
        let Some(code) = self.workspace.read(cx).primary() else {
            return;
        };
        let call = code.call("settings.get", json!({}));
        cx.spawn(async move |this, cx| {
            let Ok(settings) = call.await else { return };
            let _ = this.update(cx, |v, cx| {
                v.pinned = settings["places"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|p| p.as_str().map(str::to_string))
                    .collect();
                cx.notify();
            });
        })
        .detach();
    }

    /// Pins a folder to the places, or unpins it, in the Code settings.
    pub fn pin(&mut self, dir: &str, on: bool, cx: &mut Context<Self>) {
        let Some(code) = self.workspace.read(cx).primary() else {
            return;
        };
        let dir = dir.to_string();
        let get = code.call("settings.get", json!({}));
        cx.spawn(async move |this, cx| {
            let Ok(mut settings) = get.await else { return };
            let mut places: Vec<String> = settings["places"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|p| p.as_str().map(str::to_string))
                .filter(|p| *p != dir)
                .collect();
            if on {
                places.push(dir);
            }
            settings["places"] = json!(places);
            let set = code.call("settings.set", json!({ "settings": settings }));
            if set.await.is_ok() {
                let _ = this.update(cx, |v, cx| {
                    v.pinned = places;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Goes to a path typed: a folder is shown, a file shown in its folder
    /// and opened; ~ is the home folder, and a path not from / is from the
    /// folder shown.
    fn go(&mut self, typed: &str, window: &mut Window, cx: &mut Context<Self>) {
        let at = self.machine_at();
        let home = self.workspace.read(cx).home().unwrap_or("/").to_string();
        let p = resolve(typed, &at, &home);
        let Some(code) = self.workspace.read(cx).primary() else {
            return;
        };
        let list = code.call("fs.list", json!({ "path": p }));
        let probe = code.call("fs.probe", json!({ "path": p }));
        cx.spawn_in(window, async move |this, cx| {
            let is_dir = list.await.is_ok();
            let is_file = !is_dir && probe.await.is_ok();
            let _ = this.update_in(cx, |v, window, cx| {
                if is_dir {
                    v.show_here(&p, Some(window), cx);
                } else if is_file {
                    let parent = parent_of(&p);
                    v.show_here(&parent, Some(window), cx);
                    v.selected = Some(Selection {
                        root: None,
                        path: p.clone(),
                    });
                    cx.emit(OpenFile {
                        root: "/".into(),
                        path: p.clone(),
                    });
                } else {
                    window.push_notification(
                        gpui_component::notification::Notification::error(format!(
                            "{p} does not exist."
                        )),
                        cx,
                    );
                }
            });
        })
        .detach();
    }

    /// Fills in the rest of a folder's name being typed, as far as the
    /// folders it could be agree.
    fn complete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((field, _)) = &self.path_field else {
            return;
        };
        let field = field.clone();
        let typed = field.read(cx).value().to_string();
        let home = self.workspace.read(cx).home().unwrap_or("/").to_string();
        let full = match typed.strip_prefix('~') {
            Some(rest) => format!("{home}{rest}"),
            None => typed.clone(),
        };
        let (dir, part) = match full.rsplit_once('/') {
            Some(("", part)) => ("/".to_string(), part.to_string()),
            Some((d, part)) => (d.to_string(), part.to_string()),
            None => return,
        };
        let Some(code) = self.workspace.read(cx).primary() else {
            return;
        };
        let call = code.call("fs.list", json!({ "path": dir }));
        cx.spawn_in(window, async move |_, cx| {
            let Ok(list) = call.await else { return };
            let names: Vec<String> = serde_json::from_value::<Vec<Entry>>(list)
                .unwrap_or_default()
                .into_iter()
                .filter(|e| e.dir)
                .map(|e| e.name)
                .collect();
            let Some(done) = completion(&dir, &part, &names) else {
                return;
            };
            let _ = cx.update(|window, cx| {
                field.update(cx, |f, cx| f.set_value(done, window, cx));
            });
        })
        .detach();
    }

    pub fn scope(&self) -> Scope {
        self.scope
    }

    pub fn set_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        self.scope = scope;
        let at = self.machine_at();
        if scope == Scope::Filesystem && !self.machine.children.contains_key(&at) {
            self.load_machine(&at, cx);
        }
        cx.notify();
    }

    fn heard(&mut self, e: &Event, cx: &mut Context<Self>) {
        match e {
            // The home folder is known once connected, and is where the
            // Filesystem window starts.
            Event::Projects if self.scope == Scope::Filesystem => {
                self.sync(cx);
                self.go_home(cx);
                let at = self.machine_at();
                if !self.machine.children.contains_key(&at) {
                    self.load_machine(&at, cx);
                }
                if self.pinned.is_empty() {
                    self.read_pinned(cx);
                }
            }
            Event::Projects => self.sync(cx),
            Event::Heard { event, .. }
                if event == "settings.changed" && self.scope == Scope::Filesystem =>
            {
                self.read_pinned(cx)
            }
            Event::Heard {
                root,
                event,
                params,
            } if event == "fs.changed" && root == PRIMARY => {
                for dir in dirs(params) {
                    if self.machine.children.contains_key(&dir) {
                        self.load_machine(&dir, cx);
                    }
                }
            }
            Event::Heard {
                root,
                event,
                params,
            } if event == "fs.changed" => {
                let Some(i) = self.projects.iter().position(|p| &p.root == root) else {
                    return;
                };
                for dir in dirs(params) {
                    let rel = if &dir == root {
                        Some(String::new())
                    } else {
                        dir.strip_prefix(&format!("{root}/")).map(str::to_string)
                    };
                    if let Some(rel) = rel
                        && self.projects[i].tree.children.contains_key(&rel)
                    {
                        self.load(i, &rel, cx);
                    }
                }
            }
            Event::Heard { root, event, .. } if event == "git.changed" => {
                if let Some(i) = self.projects.iter().position(|p| &p.root == root) {
                    self.git(i, cx);
                }
            }
            _ => {}
        }
    }

    /// Keeps a tree for each of the workspace's projects, in its order,
    /// reading those it has not shown before.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let roots: Vec<String> = self
            .workspace
            .read(cx)
            .projects()
            .iter()
            .map(|f| f.root.clone())
            .collect();
        let mut old = std::mem::take(&mut self.projects);
        for root in roots {
            if let Some(i) = old.iter().position(|p| p.root == root) {
                self.projects.push(old.remove(i));
                continue;
            }
            self.projects.push(Project {
                root,
                tree: Tree::default(),
                git: HashMap::new(),
                repos: vec![],
                branch: None,
                missing: None,
                open: true,
            });
            let i = self.projects.len() - 1;
            self.check(i, cx);
            self.load(i, "", cx);
            self.git(i, cx);
        }
        cx.notify();
    }

    fn code(&self, i: usize, cx: &Context<Self>) -> Option<Code> {
        self.workspace.read(cx).code(&self.projects.get(i)?.root)
    }

    /// Lists a project's folder, by its path from the root.
    fn load(&mut self, i: usize, rel: &str, cx: &mut Context<Self>) {
        let Some(code) = self.code(i, cx) else {
            return;
        };
        let call = code.call("fs.list", json!({ "path": rel }));
        let (root, rel) = (self.projects[i].root.clone(), rel.to_string());
        cx.spawn(async move |this, cx| {
            let result = call.await;
            let _ = this.update(cx, |v, cx| {
                let Some(p) = v.projects.iter_mut().find(|p| p.root == root) else {
                    return;
                };
                put(&mut p.tree, &rel, result);
                cx.notify();
            });
        })
        .detach();
    }

    /// Lists a folder of the machine, by its absolute path.
    fn load_machine(&mut self, abs: &str, cx: &mut Context<Self>) {
        let Some(code) = self.workspace.read(cx).primary() else {
            return;
        };
        let call = code.call("fs.list", json!({ "path": abs }));
        let abs = abs.to_string();
        cx.spawn(async move |this, cx| {
            let result = call.await;
            let _ = this.update(cx, |v, cx| {
                put(&mut v.machine, &abs, result);
                cx.notify();
            });
        })
        .detach();
    }

    /// Lists a project's folder through the editor folder's connection, to
    /// say whether it is there: a project's own connection is refused for
    /// a folder that is not.
    fn check(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(code) = self.workspace.read(cx).primary() else {
            return;
        };
        let root = self.projects[i].root.clone();
        let call = code.call("fs.list", json!({ "path": root }));
        cx.spawn(async move |this, cx| {
            let missing = call.await.err();
            let _ = this.update(cx, |v, cx| {
                if let Some(p) = v.projects.iter_mut().find(|p| p.root == root) {
                    p.missing = missing;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Reads what git says of a project's files.
    fn git(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(code) = self.code(i, cx) else {
            return;
        };
        let call = code.call("git.status", json!({}));
        let root = self.projects[i].root.clone();
        cx.spawn(async move |this, cx| {
            let Ok(status) = call.await else { return };
            let _ = this.update(cx, |v, cx| {
                if let Some(p) = v.projects.iter_mut().find(|p| p.root == root) {
                    p.git = marks(&status);
                    p.branch = branch_label(&status);
                    p.repos = status["repos"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|r| r["path"].as_str().map(str::to_string))
                        .collect();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// IntelliJ's Collapse All: every folder closed, the projects' own
    /// rows left as they are.
    pub fn collapse_all(&mut self, cx: &mut Context<Self>) {
        match self.scope {
            Scope::Projects => {
                for p in &mut self.projects {
                    p.tree.expanded.clear();
                }
            }
            Scope::Filesystem => self.machine.expanded.clear(),
        }
        cx.notify();
    }

    fn toggle_project(&mut self, i: usize, cx: &mut Context<Self>) {
        if let Some(p) = self.projects.get_mut(i) {
            p.open = !p.open;
            cx.notify();
        }
    }

    /// Opens or closes a project's folder, listing it the first time.
    fn toggle(&mut self, i: usize, rel: &str, cx: &mut Context<Self>) {
        let Some(p) = self.projects.get_mut(i) else {
            return;
        };
        if !p.tree.expanded.remove(rel) {
            p.tree.expanded.insert(rel.to_string());
            if !p.tree.children.contains_key(rel) {
                self.load(i, rel, cx);
            }
        }
        cx.notify();
    }

    fn toggle_machine(&mut self, abs: &str, cx: &mut Context<Self>) {
        if !self.machine.expanded.remove(abs) {
            self.machine.expanded.insert(abs.to_string());
            if !self.machine.children.contains_key(abs) {
                self.load_machine(abs, cx);
            }
        }
        cx.notify();
    }

    pub fn selected(&self) -> Option<&Selection> {
        self.selected.as_ref()
    }

    /// The rows shown, in order, as the keys move over them.
    fn visible(&self) -> Vec<Visible> {
        let mut out = vec![];
        let row = |r: Row, root: Option<String>| Visible {
            sel: Selection { root, path: r.path },
            project: r.project,
            depth: r.depth,
            dir: r.dir,
            open: r.open,
        };
        match self.scope {
            Scope::Projects => {
                for (i, proj) in self.projects.iter().enumerate() {
                    out.push(Visible {
                        sel: Selection {
                            root: Some(proj.root.clone()),
                            path: String::new(),
                        },
                        project: Some(i),
                        depth: 0,
                        dir: true,
                        open: proj.open,
                    });
                    if proj.open {
                        let mut rs = vec![];
                        rows(&proj.tree, Some(i), &proj.git, "", 1, self.shown, &mut rs);
                        out.extend(rs.into_iter().map(|r| row(r, Some(proj.root.clone()))));
                    }
                }
            }
            Scope::Filesystem => {
                let mut rs = vec![];
                rows(
                    &self.machine,
                    None,
                    &HashMap::new(),
                    &self.machine_at(),
                    0,
                    self.shown,
                    &mut rs,
                );
                out.extend(rs.into_iter().map(|r| row(r, None)));
            }
        }
        out
    }

    /// Selects the row at an index of the rows shown, scrolling to it.
    fn select_at(&mut self, rows: &[Visible], i: usize, cx: &mut Context<Self>) {
        if let Some(r) = rows.get(i) {
            self.selected = Some(r.sel.clone());
            self.also.clear();
            self.anchor = Some(r.sel.clone());
            self.reveal.set(true);
            cx.notify();
        }
    }

    /// Every row chosen: the selected one first.
    pub fn chosen(&self) -> Vec<Selection> {
        self.selected.iter().chain(&self.also).cloned().collect()
    }

    fn is_chosen(&self, sel: &Selection) -> bool {
        self.selected.as_ref() == Some(sel) || self.also.contains(sel)
    }

    /// A click on a row: alone, with ⌘ added to or taken from those
    /// chosen, with ⇧ the rows from the last plain click to it.
    fn click_select(&mut self, sel: Selection, m: gpui::Modifiers) {
        if m.shift {
            let rows = self.visible();
            let anchor = self.anchor.clone().or_else(|| self.selected.clone());
            let a = anchor.and_then(|a| rows.iter().position(|r| r.sel == a));
            let b = rows.iter().position(|r| r.sel == sel);
            if let (Some(a), Some(b)) = (a, b) {
                self.also = rows[a.min(b)..=a.max(b)]
                    .iter()
                    .map(|r| r.sel.clone())
                    .filter(|s| s != &sel)
                    .collect();
                self.selected = Some(sel);
                return;
            }
        }
        if toggles(m) {
            if self.selected.as_ref() == Some(&sel) {
                self.selected = if self.also.is_empty() {
                    Some(sel.clone())
                } else {
                    Some(self.also.remove(0))
                };
            } else if let Some(i) = self.also.iter().position(|s| s == &sel) {
                self.also.remove(i);
            } else {
                if let Some(old) = self.selected.take() {
                    self.also.push(old);
                }
                self.selected = Some(sel.clone());
            }
            self.anchor = Some(sel);
            return;
        }
        self.selected = Some(sel.clone());
        self.also.clear();
        self.anchor = Some(sel);
    }

    /// ⇧↑ and ⇧↓: the range from where it started grows or shrinks.
    fn extend_by(&mut self, by: i64, cx: &mut Context<Self>) {
        let rows = self.visible();
        let Some(at) = self.at(&rows) else {
            return self.select_by(by, cx);
        };
        let to = (at as i64 + by).clamp(0, rows.len() as i64 - 1) as usize;
        let sel = rows[to].sel.clone();
        if self.anchor.is_none() {
            self.anchor = self.selected.clone();
        }
        self.click_select(sel, gpui::Modifiers::shift());
        self.reveal.set(true);
        cx.notify();
    }

    /// What a menu or key acts on: every row chosen, when the one it is
    /// about is among them, else that one alone.
    fn targets_for(&self, t: &Target, cx: &App) -> Vec<Target> {
        let sel = Selection {
            root: t.root.clone(),
            path: t.relative_to_tree(),
        };
        if !self.is_chosen(&sel) || self.also.is_empty() {
            return vec![t.clone()];
        }
        let rows = self.visible();
        self.chosen()
            .iter()
            .filter_map(|s| {
                let dir = rows.iter().find(|r| &r.sel == s).is_some_and(|r| r.dir);
                self.target(s.root.as_deref(), &s.path, dir, cx)
            })
            .collect()
    }

    /// Moves the selection by some rows, up for a negative count; with
    /// nothing selected, the first row is.
    fn select_by(&mut self, by: i64, cx: &mut Context<Self>) {
        let rows = self.visible();
        if rows.is_empty() {
            return;
        }
        let at = self.at(&rows);
        let i = match at {
            Some(i) => (i as i64 + by).clamp(0, rows.len() as i64 - 1) as usize,
            None => 0,
        };
        self.select_at(&rows, i, cx);
    }

    fn at(&self, rows: &[Visible]) -> Option<usize> {
        let sel = self.selected.as_ref()?;
        rows.iter().position(|r| &r.sel == sel)
    }

    /// Opens or closes a folder row, a project's own among them.
    fn toggle_row(&mut self, r: &Visible, cx: &mut Context<Self>) {
        match (r.project, r.sel.path.as_str()) {
            (Some(i), "") => self.toggle_project(i, cx),
            (Some(i), path) => self.toggle(i, path, cx),
            (None, path) => self.toggle_machine(path, cx),
        }
    }

    /// Right: a shut folder opens; an open one gives way to its first row.
    fn expand_selected(&mut self, cx: &mut Context<Self>) {
        let rows = self.visible();
        let Some(i) = self.at(&rows) else {
            return self.select_by(0, cx);
        };
        let r = rows[i].clone();
        if r.dir && !r.open {
            self.toggle_row(&r, cx);
        } else if r.dir && rows.get(i + 1).is_some_and(|n| n.depth > r.depth) {
            self.select_at(&rows, i + 1, cx);
        }
    }

    /// Left: an open folder shuts; anything else gives way to its folder.
    fn collapse_selected(&mut self, cx: &mut Context<Self>) {
        let rows = self.visible();
        let Some(i) = self.at(&rows) else {
            return self.select_by(0, cx);
        };
        let r = rows[i].clone();
        if r.dir && r.open {
            self.toggle_row(&r, cx);
        } else if let Some(parent) = rows[..i].iter().rposition(|p| p.depth < r.depth) {
            self.select_at(&rows, parent, cx);
        }
    }

    /// Enter: a file opens in the editor; a folder opens or shuts.
    fn open_selected(&mut self, cx: &mut Context<Self>) {
        let rows = self.visible();
        let Some(i) = self.at(&rows) else {
            return;
        };
        let r = rows[i].clone();
        if r.dir {
            self.toggle_row(&r, cx);
        } else {
            cx.emit(OpenFile {
                root: r.sel.root.clone().unwrap_or_else(|| "/".into()),
                path: r.sel.path.clone(),
            });
        }
    }

    /// What the selected row is, for the menu's actions run from keys.
    /// Copy… or Move… of what is selected, which is then selected where it
    /// went.
    fn transfer(&mut self, op: crate::transfer::Op, window: &mut Window, cx: &mut Context<Self>) {
        let Some(t) = self.selected_target(cx).filter(|t| !t.is_root()) else {
            return;
        };
        let view = cx.entity().downgrade();
        crate::transfer::ask(op, &t, window, cx, move |abs, _, cx| {
            let _ = view.update(cx, |v, cx| v.reveal(&abs, cx));
        });
    }

    /// Moves what was dragged into a folder, or copies it with Option held;
    /// a name the folder has is asked about. What went is selected.
    fn drop_entry(
        &mut self,
        d: &DraggedEntry,
        into: &Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let to = into.folder();
        let from = d.0.clone();
        if !may_drop(&from.abs, from.dir, &to) {
            return;
        }
        let op = if window.modifiers().alt {
            "copy"
        } else {
            "move"
        };
        let doing = if op == "copy" { "Copying" } else { "Moving" };
        let handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let transfer = |clash: &str| {
                from.code.call(
                    "fs.transfer",
                    json!({ "op": op, "from": [from.abs], "to": to, "clash": clash }),
                )
            };
            let mut result = transfer("ask").await;
            let clashes: Vec<String> = match &result {
                Ok(r) => r["clashes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|c| c.as_str().map(str::to_string))
                    .collect(),
                Err(_) => vec![],
            };
            if !clashes.is_empty() {
                let (tx, rx) = async_channel::bounded(1);
                let at = to.clone();
                let _ = handle.update(cx, move |_, window, cx| {
                    crate::updown::ask_clash(&clashes, &at, doing, tx, window, cx)
                });
                let Some(choice) = rx.recv().await.ok().flatten() else {
                    return;
                };
                result = transfer(choice.param()).await;
            }
            let _ = handle.update(cx, |_, window, cx| match result {
                Ok(r) => {
                    let done = crate::filehistory::Done::of_transfer(&from.code, op == "move", &r);
                    if let Some(done) = done {
                        crate::filehistory::record(done, cx);
                    }
                    if let Some(went) = r["done"][0]["to"].as_str() {
                        let went = went.to_string();
                        let _ = this.update(cx, |v, cx| v.reveal(&went, cx));
                    }
                }
                Err(e) => gpui_component::WindowExt::push_notification(
                    window,
                    gpui_component::notification::Notification::error(e),
                    cx,
                ),
            });
        })
        .detach();
    }

    /// Uploads files dropped from this computer into a folder.
    fn upload_dropped(
        &mut self,
        paths: &[std::path::PathBuf],
        into: &Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let uploads = crate::updown::uploads_of(paths);
        let view = cx.entity().downgrade();
        crate::updown::upload(
            into.code.clone(),
            uploads,
            into.folder(),
            window,
            cx,
            move |made, _, cx| {
                if let Some(first) = made.first() {
                    let _ = view.update(cx, |v, cx| v.reveal(first, cx));
                }
            },
        );
    }

    /// What the menu says of a file: its git mark, whether it may be run,
    /// and whether it is in one of its project's repositories.
    fn about(&self, t: &Target) -> (Option<char>, bool, bool) {
        let path = t.relative();
        let (tree, mark, repo) = match &t.root {
            Some(root) => match self.projects.iter().find(|p| &p.root == root) {
                Some(p) => (
                    &p.tree,
                    p.git.get(&path).copied(),
                    p.repos
                        .iter()
                        .any(|r| r.is_empty() || &path == r || path.starts_with(&format!("{r}/"))),
                ),
                None => return (None, false, false),
            },
            None => (&self.machine, None, false),
        };
        let (dir, name) = match t.abs.rsplit_once('/') {
            Some((d, n)) => (d.to_string(), n),
            None => (String::new(), t.abs.as_str()),
        };
        let key = match &t.root {
            Some(root) => dir
                .strip_prefix(root.trim_end_matches('/'))
                .map(|r| r.trim_start_matches('/').to_string())
                .unwrap_or_default(),
            None if dir.is_empty() => "/".into(),
            None => dir,
        };
        let exec = tree
            .children
            .get(&key)
            .and_then(|es| es.iter().find(|e| e.name == name))
            .is_some_and(|e| e.exec);
        (mark, exec, repo)
    }

    fn selected_target(&self, cx: &App) -> Option<Target> {
        let rows = self.visible();
        let r = rows.get(self.at(&rows)?)?;
        self.target(r.sel.root.as_deref(), &r.sel.path, r.dir, cx)
    }

    /// Cut or Copy of the rows chosen, to paste.
    fn take(&mut self, cut: bool, cx: &mut Context<Self>) {
        if let Some(t) = self.selected_target(cx) {
            let all: Vec<Target> = self
                .targets_for(&t, cx)
                .into_iter()
                .filter(|t| !(cut && t.is_root()))
                .collect();
            if let Some(first) = all.first() {
                self.taken = Some(Taken {
                    code: first.code.clone(),
                    paths: all.iter().map(|t| t.abs.clone()).collect(),
                    cut,
                });
            }
        }
    }

    /// How many rows the tree shows at once, for Page Up and Page Down.
    fn page(&self) -> i64 {
        (f32::from(self.scroll.bounds().size.height) / 20.)
            .floor()
            .max(1.) as i64
    }

    /// Shows a file in the tree: the project holding it open (or, in the
    /// machine's files, /), the folders down to it expanded, and it
    /// selected. A file in a project inside another is shown in the
    /// project the row selected is in when that row is the file (the one
    /// it was opened from), else in the innermost. False when the file is
    /// in no project the tree shows.
    pub fn reveal(&mut self, abs: &str, cx: &mut Context<Self>) -> bool {
        let within = |p: &Project| {
            let root = p.root.trim_end_matches('/');
            abs.strip_prefix(&format!("{root}/")).map(str::to_string)
        };
        let selected = self.selected.as_ref().and_then(|s| {
            let i = self
                .projects
                .iter()
                .position(|p| Some(&p.root) == s.root.as_ref())?;
            (within(&self.projects[i]).as_ref() == Some(&s.path)).then_some(i)
        });
        let at = selected
            .or_else(|| {
                (0..self.projects.len())
                    .filter(|&i| within(&self.projects[i]).is_some())
                    .max_by_key(|&i| self.projects[i].root.len())
            })
            .and_then(|i| {
                let rel = within(&self.projects[i])?;
                Some((i, self.projects[i].root.clone(), rel))
            });
        match (self.scope, at) {
            (Scope::Projects, None) => return false,
            (Scope::Projects, Some((i, root, rel))) => {
                self.projects[i].open = true;
                let mut dir = String::new();
                for part in rel
                    .split('/')
                    .collect::<Vec<_>>()
                    .split_last()
                    .map_or(&[][..], |(_, d)| d)
                {
                    dir = if dir.is_empty() {
                        part.to_string()
                    } else {
                        format!("{dir}/{part}")
                    };
                    if self.projects[i].tree.expanded.insert(dir.clone())
                        && !self.projects[i].tree.children.contains_key(&dir)
                    {
                        self.load(i, &dir, cx);
                    }
                }
                self.selected = Some(Selection {
                    root: Some(root),
                    path: rel,
                });
            }
            (Scope::Filesystem, _) => {
                // A path outside the folder shown is shown from its own.
                let at = self.machine_at();
                let inside = at == "/" || abs.starts_with(&format!("{at}/"));
                if !inside {
                    self.show_here(&parent_of(abs), None, cx);
                }
                let at = self.machine_at();
                let below = if at == "/" {
                    abs.trim_start_matches('/')
                } else {
                    abs.strip_prefix(&format!("{at}/")).unwrap_or(abs)
                };
                let mut dir = if at == "/" { String::new() } else { at.clone() };
                for part in below
                    .split('/')
                    .collect::<Vec<_>>()
                    .split_last()
                    .map_or(&[][..], |(_, d)| d)
                {
                    dir = format!("{dir}/{part}");
                    if self.machine.expanded.insert(dir.clone())
                        && !self.machine.children.contains_key(&dir)
                    {
                        self.load_machine(&dir, cx);
                    }
                }
                self.selected = Some(Selection {
                    root: None,
                    path: abs.to_string(),
                });
            }
        }
        self.reveal.set(true);
        cx.notify();
        true
    }

    /// The projects' roots, in order.
    pub fn roots(&self) -> Vec<String> {
        self.projects.iter().map(|p| p.root.clone()).collect()
    }

    /// Opens a project's folders down to rel, listing each, for tests and
    /// for revealing a file.
    pub fn expand(&mut self, root: &str, rel: &str, cx: &mut Context<Self>) {
        let Some(i) = self.projects.iter().position(|p| p.root == root) else {
            return;
        };
        let mut at = String::new();
        for part in rel.split('/').filter(|s| !s.is_empty()) {
            at = if at.is_empty() {
                part.to_string()
            } else {
                format!("{at}/{part}")
            };
            if !self.projects[i].tree.expanded.contains(&at) {
                self.toggle(i, &at.clone(), cx);
            }
        }
    }
}

/// The folders an fs.changed event names, absolute.
fn dirs(v: &Value) -> Vec<String> {
    v["dirs"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|d| d.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Keeps a folder's listing, folders first and then by name, or why it
/// could not be read.
fn put(tree: &mut Tree, path: &str, result: Result<Value, String>) {
    match result.and_then(|v| serde_json::from_value::<Vec<Entry>>(v).map_err(|e| e.to_string())) {
        Ok(mut entries) => {
            // A repository's own store is shown as what git does not track.
            for e in entries.iter_mut().filter(|e| e.dir && e.name == ".git") {
                e.ignored = true;
            }
            entries.sort_by(|a, b| {
                b.dir
                    .cmp(&a.dir)
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            });
            tree.children.insert(path.to_string(), entries);
            tree.errors.remove(path);
        }
        Err(e) => {
            tree.errors.insert(path.to_string(), e);
        }
    }
}

/// A project's branch from git.status, as the web's Workspace shows it:
/// the repository the folder is in, else its only one, with how many
/// commits it is ahead and behind its upstream ("main ↑2 ↓1").
pub fn branch_label(status: &Value) -> Option<String> {
    let repos = status["repos"].as_array()?;
    let repo = repos
        .iter()
        .find(|r| r["kind"] == "folder")
        .or(if repos.len() == 1 {
            repos.first()
        } else {
            None
        })?;
    let mut out = repo["branch"].as_str()?.to_string();
    for (key, arrow) in [("ahead", '↑'), ("behind", '↓')] {
        if let Some(n) = repo[key].as_i64().filter(|n| *n > 0) {
            out.push_str(&format!(" {arrow}{n}"));
        }
    }
    Some(out)
}

/// Each changed file's mark from git.status: M modified, A added or new,
/// D deleted, ! in conflict.
pub fn marks(status: &Value) -> HashMap<String, char> {
    let mut out = HashMap::new();
    for c in status["changes"].as_array().into_iter().flatten() {
        let Some(path) = c["path"].as_str() else {
            continue;
        };
        let (i, w) = (
            c["index"].as_str().unwrap_or(""),
            c["worktree"].as_str().unwrap_or(""),
        );
        let mark = if i == "U" || w == "U" {
            '!'
        } else if i == "?" || i == "A" || w == "A" {
            'A'
        } else if i == "D" || w == "D" {
            'D'
        } else {
            'M'
        };
        out.insert(path.to_string(), mark);
    }
    out
}

/// The folder a path is in; / for / and what is in it.
pub fn parent_of(path: &str) -> String {
    match path.trim_end_matches('/').rsplit_once('/') {
        Some(("", _)) | None => "/".into(),
        Some((d, _)) => d.into(),
    }
}

/// A path typed in the Filesystem window as an absolute one: ~ is the home
/// folder, and a path not from / is from the folder shown.
pub fn resolve(typed: &str, at: &str, home: &str) -> String {
    let t = typed.trim();
    let p = if t == "~" {
        home.to_string()
    } else if let Some(rest) = t.strip_prefix("~/") {
        format!("{}/{rest}", home.trim_end_matches('/'))
    } else if t.starts_with('/') {
        t.to_string()
    } else {
        format!("{}/{t}", at.trim_end_matches('/'))
    };
    match p.trim_end_matches('/') {
        "" => "/".into(),
        p => p.into(),
    }
}

/// What Tab makes of a folder's name being typed: the rest of it as far as
/// the folders it could be agree, a slash after a name that is whole; None
/// when no folder starts so. Hidden folders count only for a name typed
/// with its dot.
pub fn completion(dir: &str, part: &str, folders: &[String]) -> Option<String> {
    let names: Vec<&String> = folders
        .iter()
        .filter(|n| n.starts_with(part) && (part.starts_with('.') || !n.starts_with('.')))
        .collect();
    let first = names.first()?;
    let mut common: String = first.to_string();
    for n in &names {
        while !n.starts_with(&common) {
            common.pop();
        }
    }
    let dir = dir.trim_end_matches('/');
    Some(if names.len() == 1 {
        format!("{dir}/{common}/")
    } else {
        format!("{dir}/{common}")
    })
}

/// One row of the tree as drawn.
struct Row {
    depth: usize,
    name: String,
    dir: bool,
    open: bool,
    ignored: bool,
    mark: Option<char>,
    /// The project's index, or None for the machine's.
    project: Option<usize>,
    path: String,
    /// A file's size, shown in the Filesystem window; whether the user
    /// may not write it.
    size: Option<u64>,
    readonly: bool,
}

/// Which files the tree shows, as the window's options say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Shown {
    hidden: bool,
    ignored: bool,
}

impl Shown {
    fn of(cx: &gpui::App) -> Shown {
        let s = crate::settings::Settings::get(cx);
        Shown {
            hidden: s.show_hidden,
            ignored: s.show_ignored,
        }
    }

    fn shows(self, e: &Entry) -> bool {
        (self.hidden || !e.name.starts_with('.')) && (self.ignored || !e.ignored)
    }
}

fn rows(
    tree: &Tree,
    project: Option<usize>,
    git: &HashMap<String, char>,
    at: &str,
    depth: usize,
    shown: Shown,
    out: &mut Vec<Row>,
) {
    let Some(entries) = tree.children.get(at) else {
        return;
    };
    for e in entries.iter().filter(|e| shown.shows(e)) {
        let path = match (project, at) {
            (Some(_), "") => e.name.clone(),
            (None, "/") => format!("/{}", e.name),
            _ => format!("{at}/{}", e.name),
        };
        let open = e.dir && tree.expanded.contains(&path);
        out.push(Row {
            depth,
            name: e.name.clone(),
            dir: e.dir,
            open,
            ignored: e.ignored,
            mark: git.get(&path).copied(),
            project,
            path: path.clone(),
            size: (project.is_none() && !e.dir).then_some(e.size),
            readonly: e.readonly,
        });
        if open {
            rows(tree, project, git, &path, depth + 1, shown, out);
        }
    }
}

impl Render for ProjectView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::renderstats::count(crate::renderstats::PROJECT);
        let p = palette::of(cx);
        self.shown = Shown::of(cx);
        let scope = self.scope;
        let mut list = v_flex();
        // How many rows are in the list so far, and where the selected one
        // is.
        let mut n = 0usize;
        let mut at = None;
        let mut naming_at = None;
        let ws = self.workspace.read(cx);
        let state = ws.state().clone();
        let names: Vec<(String, String)> = self
            .projects
            .iter()
            .map(|proj| {
                let name = ws
                    .projects()
                    .iter()
                    .find(|f| f.root == proj.root)
                    .map(|f| f.name.clone())
                    .unwrap_or_default();
                (name, ws.shown(&proj.root))
            })
            .collect();
        match (&state, scope) {
            (State::Connecting, _) => list = list.child(muted("Connecting…", &p)),
            (State::Reconnecting(_), _) => {
                list = list.child(crate::workspace::reconnecting(
                    &self.workspace,
                    "project-retry",
                    &p,
                    cx,
                ))
            }
            (State::Failed(e), _) => {
                list = list.child(muted(format!("Could not reach the Code service: {e}"), &p))
            }
            (State::Ready, Scope::Projects) => {
                if self.projects.is_empty() {
                    list = list.child(muted("The environment has no projects.", &p));
                }
                for (i, proj) in self.projects.iter().enumerate() {
                    // A project's own row is selected as its files are,
                    // with its path from its root empty.
                    let me = Selection {
                        root: Some(proj.root.clone()),
                        path: String::new(),
                    };
                    let selected = self.selected.as_ref() == Some(&me);
                    if selected {
                        at = Some(n);
                    }
                    n += 1;
                    let (on_click, on_right) = (me.clone(), me);
                    let into = self.target(Some(&proj.root), "", true, cx);
                    let (into, into_files) = (into.clone(), into);
                    let soft = p.accent_soft;
                    // A folder in the workspace that cannot be read, as the
                    // web's Workspace shows one that does not exist.
                    let missing = proj.missing.clone();
                    let gone = missing.as_ref().map(|e| {
                        let lower = e.to_lowercase();
                        if lower.contains("no such file")
                            || lower.contains("not found")
                            || lower.contains("does not exist")
                        {
                            "does not exist".to_string()
                        } else {
                            e.clone()
                        }
                    });
                    list = list.child(
                        h_flex()
                            .id(("project", i))
                            .debug_selector({
                                let root = proj.root.clone();
                                move || format!("project-row-{root}")
                            })
                            .drag_over::<DraggedEntry>(move |s, _, _, _| s.bg(soft))
                            .drag_over::<gpui::ExternalPaths>(move |s, _, _, _| s.bg(soft))
                            .on_drop(cx.listener(move |v, d: &DraggedEntry, window, cx| {
                                if let Some(into) = &into {
                                    v.drop_entry(d, into, window, cx)
                                }
                            }))
                            .on_drop(cx.listener(
                                move |v, paths: &gpui::ExternalPaths, window, cx| {
                                    if let Some(into) = &into_files {
                                        v.upload_dropped(paths.paths(), into, window, cx)
                                    }
                                },
                            ))
                            .h(px(22.))
                            .gap(px(4.))
                            .px(px(4.))
                            .rounded(px(4.))
                            .cursor_pointer()
                            .when(selected, |d| d.bg(p.selection))
                            .when(!selected, |d| d.hover(|s| s.bg(p.surface_2)))
                            .when(missing.is_none(), |d| d.child(chevron(proj.open, &p)))
                            .when(missing.is_some(), |d| d.child(div().w(px(10.)).flex_none()))
                            .child(
                                svg()
                                    .path(assets::icon(if missing.is_some() {
                                        "folder-x"
                                    } else {
                                        "folder"
                                    }))
                                    .size(px(14.))
                                    .flex_none()
                                    .text_color(if missing.is_some() { p.bad } else { p.accent }),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(names[i].0.clone()),
                            )
                            .child(div().min_w_0().truncate().text_color(p.muted).child(
                                match &gone {
                                    Some(why) => format!("{} {why}", names[i].1),
                                    None => names[i].1.clone(),
                                },
                            ))
                            .when_some(proj.branch.clone().filter(|_| missing.is_none()), |d, b| {
                                d.child(
                                    h_flex()
                                        .flex_none()
                                        .gap(px(3.))
                                        .text_size(px(11.))
                                        .text_color(p.muted)
                                        .child(
                                            svg()
                                                .path(assets::icon("branch"))
                                                .size(px(11.))
                                                .text_color(p.muted),
                                        )
                                        .child(b),
                                )
                            })
                            .when_some(missing.clone(), |d, why| {
                                let (root, ws) = (proj.root.clone(), self.workspace.clone());
                                d.tooltip(move |window, cx| {
                                    gpui_component::tooltip::Tooltip::new(why.clone())
                                        .build(window, cx)
                                })
                                .child(div().flex_1())
                                .child(
                                    gpui_component::button::Button::new(("remove-missing", i))
                                        .xsmall()
                                        .label("Remove")
                                        .on_click(move |_, window, cx| {
                                            cx.stop_propagation();
                                            treeops::change_workspace(
                                                &ws,
                                                treeops::Reorder::Remove(root.clone()),
                                                window,
                                                cx,
                                            )
                                        }),
                                )
                            })
                            .on_click(cx.listener(move |v, _, window, cx| {
                                window.focus(&v.focus, cx);
                                v.selected = Some(on_click.clone());
                                v.toggle_project(i, cx)
                            }))
                            .on_mouse_down(
                                gpui::MouseButton::Right,
                                cx.listener(move |v, _, _, cx| {
                                    v.selected = Some(on_right.clone());
                                    cx.notify();
                                }),
                            )
                            .context_menu({
                                let t = self.target(Some(&proj.root), "", true, cx);
                                let view = cx.entity().downgrade();
                                move |menu, window, cx| match &t {
                                    Some(t) => {
                                        crate::ui::modal(cx);
                                        tree_menu(menu, t, &view, window, cx)
                                    }
                                    None => menu,
                                }
                            }),
                    );
                    if proj.open && missing.is_none() {
                        let mut out = Vec::new();
                        rows(&proj.tree, Some(i), &proj.git, "", 1, self.shown, &mut out);
                        if let Some(e) = proj.tree.errors.get("") {
                            n += 1;
                            list = list.child(muted(e.clone(), &p));
                        }
                        list = self.add_rows(
                            list,
                            out,
                            (Some(proj.root.as_str()), "", 1),
                            (&mut n, &mut at, &mut naming_at),
                            &p,
                            cx,
                        );
                    }
                }
            }
            (State::Ready, Scope::Filesystem) => {
                let root = self.machine_at();
                let mut out = Vec::new();
                rows(
                    &self.machine,
                    None,
                    &HashMap::new(),
                    &root,
                    0,
                    self.shown,
                    &mut out,
                );
                if out.is_empty() {
                    let listed = self.machine.children.contains_key(&root);
                    list = list.child(muted(
                        self.machine
                            .errors
                            .get(&root)
                            .cloned()
                            .unwrap_or(if listed {
                                "Empty".into()
                            } else {
                                format!("Loading {root}…")
                            }),
                        &p,
                    ));
                }
                list = self.add_rows(
                    list,
                    out,
                    (None, &root, 0),
                    (&mut n, &mut at, &mut naming_at),
                    &p,
                    cx,
                );
            }
        }
        // The row a name is typed in is the one kept in view.
        let at = naming_at.or(at);
        // A row revealed is scrolled into view once it is laid out, which
        // may be after its folder has been listed.
        let (handle, reveal) = (self.scroll.clone(), self.reveal.clone());
        if std::mem::take(&mut self.new_unmarked) {
            crate::ui::mark_first(window, cx);
        }
        let selected_at = self.selected_at.clone();
        let list = list.on_children_prepainted(move |rows, window, _| {
            selected_at.set(at.and_then(|i| rows.get(i).copied()));
            let (Some(i), true) = (at, reveal.get()) else {
                return;
            };
            let Some(row) = rows.get(i) else {
                return;
            };
            reveal.set(false);
            let view = handle.bounds();
            let mut offset = handle.offset();
            if row.top() < view.top() {
                offset.y += view.top() - row.top();
            } else if row.bottom() > view.bottom() {
                offset.y -= row.bottom() - view.bottom();
            } else {
                return;
            }
            handle.set_offset(offset);
            window.request_animation_frame();
        });
        v_flex()
            .size_full()
            .min_h_0()
            .text_size(px(12.))
            // While a name is typed into it, the tree's keys are the
            // field's.
            .key_context(if self.naming.is_some() {
                "ProjectTreeNaming"
            } else {
                "ProjectTree"
            })
            .track_focus(&self.focus)
            .on_action(cx.listener(|v, _: &SelectUp, _, cx| v.select_by(-1, cx)))
            .on_action(cx.listener(|v, _: &SelectDown, _, cx| v.select_by(1, cx)))
            .on_action(cx.listener(|v, _: &SelectFirst, _, cx| v.select_by(i64::MIN / 2, cx)))
            .on_action(cx.listener(|v, _: &SelectLast, _, cx| v.select_by(i64::MAX / 2, cx)))
            .on_action(cx.listener(|v, _: &PageUp, _, cx| v.select_by(-v.page(), cx)))
            .on_action(cx.listener(|v, _: &PageDown, _, cx| v.select_by(v.page(), cx)))
            .on_action(cx.listener(|v, _: &Expand, _, cx| v.expand_selected(cx)))
            .on_action(cx.listener(|v, _: &Collapse, _, cx| v.collapse_selected(cx)))
            .on_action(cx.listener(|v, _: &Open, _, cx| v.open_selected(cx)))
            .on_action(cx.listener(|_, _: &Escape, _, cx| cx.emit(Leave)))
            .on_action(cx.listener(|v, _: &ExtendUp, _, cx| v.extend_by(-1, cx)))
            .on_action(cx.listener(|v, _: &ExtendDown, _, cx| v.extend_by(1, cx)))
            .on_action(cx.listener(|v, _: &Delete, window, cx| {
                if let Some(t) = v.selected_target(cx) {
                    let all: Vec<Target> = v
                        .targets_for(&t, cx)
                        .into_iter()
                        .filter(|t| !t.is_root())
                        .collect();
                    treeops::trash_all(&all, window, cx);
                }
            }))
            .on_action(cx.listener(|v, _: &Rename, window, cx| {
                if let Some(t) = v.selected_target(cx).filter(|t| !t.is_root()) {
                    v.start_naming(Kind::Rename, &t, window, cx);
                }
            }))
            .on_action(cx.listener(|v, _: &MoveTo, window, cx| {
                v.transfer(crate::transfer::Op::Move, window, cx)
            }))
            .on_action(cx.listener(|v, _: &CopyTo, window, cx| {
                v.transfer(crate::transfer::Op::Copy, window, cx)
            }))
            .on_action(cx.listener(|v, _: &New, window, cx| v.open_new(window, cx)))
            .on_action(
                cx.listener(|_, _: &gpui_component::input::Undo, window, cx| {
                    crate::filehistory::undo(window, cx)
                }),
            )
            .on_action(
                cx.listener(|_, _: &gpui_component::input::Redo, window, cx| {
                    crate::filehistory::redo(window, cx)
                }),
            )
            .on_action(cx.listener(|v, _: &Copy, _, cx| v.take(false, cx)))
            .on_action(cx.listener(|v, _: &Cut, _, cx| v.take(true, cx)))
            .on_action(cx.listener(|v, _: &Paste, window, cx| {
                if let (Some(taken), Some(t)) = (v.taken.clone(), v.selected_target(cx)) {
                    treeops::paste(&taken, &t, window, cx);
                    if taken.cut {
                        v.taken = None;
                    }
                }
            }))
            .on_action(cx.listener(|v, _: &CopyPath, _, cx| {
                if let Some(t) = v.selected_target(cx) {
                    treeops::copy(t.abs.clone(), cx);
                }
            }))
            .when(scope == Scope::Filesystem, |d| {
                d.child(self.filesystem_header(window, &p, cx))
            })
            .child(
                scroll("project-tree", list)
                    .track_scroll(&self.scroll)
                    .flex_1()
                    .min_h_0(),
            )
            .children(upload_strips(&p, cx))
            .when_some(self.new_menu.as_ref(), |d, (menu, _)| {
                let at = self
                    .selected_at
                    .get()
                    .map(|b| b.bottom_left() + gpui::point(px(22.), px(2.)));
                d.child(
                    gpui::deferred(
                        gpui::anchored()
                            .when_some(at, |a, at| a.position(at))
                            .snap_to_window_with_margin(px(8.))
                            .child(menu.clone()),
                    )
                    .with_priority(100),
                )
            })
    }
}

impl ProjectView {
    /// The Filesystem window's head: the folder shown as a path to type
    /// (Tab completes a folder's name, Enter goes), the places to go to
    /// (home, /, the projects and the folders pinned), and the folder
    /// shown, with the way up and Reload.
    fn filesystem_header(
        &mut self,
        window: &mut Window,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let at = self.machine_at();
        if self.path_field.is_none() {
            let field = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Path starting with / or ~/")
                    .default_value(at.clone())
            });
            let sub = cx.subscribe_in(&field, window, |v, f, e: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = e {
                    let typed = f.read(cx).value().to_string();
                    v.go(&typed, window, cx);
                }
            });
            self.path_field = Some((field, sub));
        }
        let field = self.path_field.as_ref().map(|(f, _)| f.clone());
        // The field says the folder shown, but for while it is typed in.
        if let Some(f) = &field
            && !f.read(cx).focus_handle(cx).is_focused(window)
            && f.read(cx).value() != at.as_str()
        {
            let at = at.clone();
            f.update(cx, |f, cx| f.set_value(at, window, cx));
        }
        let ws = self.workspace.read(cx);
        let home = ws.home().map(str::to_string);
        let mut places: Vec<(&'static str, String, String)> = vec![];
        if let Some(h) = &home {
            places.push(("home", "Home".into(), h.clone()));
        }
        places.push(("hard-drive", "/".into(), "/".into()));
        for f in ws.projects() {
            places.push(("folder", f.name.clone(), f.root.clone()));
        }
        for pin in &self.pinned {
            let name = pin.rsplit('/').find(|s| !s.is_empty()).unwrap_or("/");
            places.push(("pin", name.to_string(), pin.clone()));
        }
        let mut seen = HashSet::new();
        places.retain(|(_, _, path)| seen.insert(path.clone()));
        let hover = p.surface_2;
        let chips = places
            .into_iter()
            .enumerate()
            .map(|(i, (icon, name, path))| {
                let on = path == at;
                let tip = path.clone();
                h_flex()
                    .id(("fs-place", i))
                    .flex_none()
                    .gap(px(4.))
                    .px(px(6.))
                    .py(px(1.))
                    .rounded(px(4.))
                    .text_size(px(11.))
                    .cursor_pointer()
                    .when(on, |d| d.bg(p.accent_soft).text_color(p.accent))
                    .when(!on, |d| d.text_color(p.muted).hover(move |s| s.bg(hover)))
                    .child(
                        svg()
                            .path(assets::icon(icon))
                            .size(px(11.))
                            .text_color(if on { p.accent } else { p.muted }),
                    )
                    .child(name)
                    .tooltip(move |window, cx| {
                        gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                    })
                    .on_click(
                        cx.listener(move |v, _, window, cx| v.show_here(&path, Some(window), cx)),
                    )
            });
        let name = if at == "/" {
            "/".to_string()
        } else {
            at.rsplit('/').next().unwrap_or(&at).to_string()
        };
        let up = parent_of(&at);
        let icon_button = |id: &'static str, icon: &'static str, tip: &'static str| {
            div()
                .id(id)
                .flex_none()
                .p(px(3.))
                .rounded(px(4.))
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .child(
                    svg()
                        .path(assets::icon(icon))
                        .size(px(12.))
                        .text_color(p.muted),
                )
                .tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(tip).build(window, cx)
                })
        };
        v_flex()
            .flex_none()
            .gap(px(4.))
            .px(px(6.))
            .pb(px(4.))
            .when_some(field, |d, field| {
                d.child(
                    div()
                        // Tab completes the folder's name rather than
                        // leaving the field; Escape puts back the folder
                        // shown.
                        .capture_key_down(cx.listener(|v, e: &gpui::KeyDownEvent, window, cx| {
                            match e.keystroke.key.as_str() {
                                "tab" if !e.keystroke.modifiers.shift => {
                                    cx.stop_propagation();
                                    v.complete(window, cx);
                                }
                                "escape" => {
                                    cx.stop_propagation();
                                    let at = v.machine_at();
                                    if let Some((f, _)) = &v.path_field {
                                        f.update(cx, |f, cx| f.set_value(at, window, cx));
                                    }
                                }
                                _ => {}
                            }
                        }))
                        .child(Input::new(&field).small()),
                )
            })
            .child(h_flex().flex_wrap().gap(px(2.)).children(chips))
            .child(
                h_flex()
                    .gap(px(5.))
                    .pt(px(2.))
                    .child(
                        svg()
                            .path(assets::icon("folder-open"))
                            .size(px(14.))
                            .text_color(p.folder),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(name),
                    )
                    .child(div().flex_1())
                    .when(at != "/", |d| {
                        d.child(icon_button("fs-up", "arrow-up", "Parent Folder").on_click(
                            cx.listener(move |v, _, window, cx| v.show_here(&up, Some(window), cx)),
                        ))
                    })
                    .child(
                        icon_button("fs-reload", "refresh", "Reload")
                            .on_click(cx.listener(|v, _, _, cx| v.reload_machine(cx))),
                    ),
            )
            .into_any_element()
    }
}

/// The uploads under way, at the window's foot: into which folder, which
/// file of how many, and how much has gone, with a bar.
fn upload_strips(p: &Palette, cx: &App) -> Vec<AnyElement> {
    crate::updown::uploads(cx)
        .into_iter()
        .map(|u| {
            let done = if u.total > 0 {
                (u.sent as f32 / u.total as f32).clamp(0., 1.)
            } else {
                0.
            };
            let folder = u.to.rsplit('/').find(|s| !s.is_empty()).unwrap_or("/");
            let which = if u.files > 1 {
                format!("Uploading file {} of {} to {folder}", u.file, u.files)
            } else {
                format!("Uploading to {folder}")
            };
            let (sent, total) = (
                crate::docker::bytes(u.sent as f64),
                crate::docker::bytes(u.total as f64),
            );
            v_flex()
                .debug_selector(|| "upload-progress".into())
                .flex_none()
                .px(px(8.))
                .py(px(5.))
                .gap(px(4.))
                .border_t_1()
                .border_color(p.border)
                .text_size(px(11.))
                .text_color(p.muted)
                .child(format!("{which} · {sent} of {total}"))
                .child(
                    div()
                        .h(px(3.))
                        .w_full()
                        .rounded(px(1.5))
                        .bg(p.surface_2)
                        .child(
                            div()
                                .h_full()
                                .rounded(px(1.5))
                                .bg(p.accent)
                                .w(gpui::relative(done)),
                        ),
                )
                .into_any_element()
        })
        .collect()
}

fn muted(text: impl Into<SharedString>, p: &Palette) -> impl IntoElement {
    div()
        .px(px(4.))
        .py(px(2.))
        .text_size(px(11.5))
        .text_color(p.muted)
        .child(text.into())
}

pub(crate) fn chevron(open: bool, p: &Palette) -> impl IntoElement {
    svg()
        .path(assets::icon(if open {
            "chevron-down"
        } else {
            "chevron-right"
        }))
        .size(px(10.))
        .flex_none()
        .text_color(p.muted)
}

/// A row's icon: a folder, open or shut, or a file.
fn kind_icon(dir: bool, open: bool, p: &Palette) -> impl IntoElement {
    let (name, colour) = match (dir, open) {
        (true, true) => ("folder-open", p.folder),
        (true, false) => ("folder", p.folder),
        _ => ("file", p.muted),
    };
    svg()
        .path(assets::icon(name))
        .size(px(14.))
        .flex_none()
        .text_color(colour)
}

impl ProjectView {
    /// What the menu acts on for a row: a project's entry by its path from
    /// the root ("" the project itself), or the machine's by its absolute
    /// path, through the connection that reaches it.
    fn target(&self, root: Option<&str>, path: &str, dir: bool, cx: &gpui::App) -> Option<Target> {
        let ws = self.workspace.read(cx);
        let (code, abs) = match root {
            Some(root) if path.is_empty() => (ws.code(root)?, root.to_string()),
            Some(root) => (ws.code(root)?, treeops::join(root, path)),
            None => (ws.primary()?, path.to_string()),
        };
        Some(Target {
            code,
            root: root.map(str::to_string),
            abs,
            dir,
        })
    }

    fn is_selected(&self, r: &Row) -> bool {
        let root = r
            .project
            .and_then(|i| self.projects.get(i))
            .map(|p| p.root.as_str());
        self.selected
            .as_ref()
            .is_some_and(|s| s.root.as_deref() == root && s.path == r.path)
    }

    fn row(&self, r: Row, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let root = r
            .project
            .and_then(|i| self.projects.get(i))
            .map(|p| p.root.clone());
        let sel = Selection {
            root: root.clone(),
            path: r.path.clone(),
        };
        let selected = self.is_chosen(&sel);
        let right = sel.clone();
        let colour = match r.mark {
            Some('M') => p.busy,
            Some('A') => p.good,
            Some('D') | Some('!') => p.bad,
            _ if r.ignored => p.muted,
            _ => p.text,
        };
        let (project, path, dir) = (r.project, r.path.clone(), r.dir);
        let target = self.target(root.as_deref(), &r.path, r.dir, cx);
        let view = cx.entity().downgrade();
        let id = SharedString::from(format!("row-{}-{}", root.as_deref().unwrap_or("/"), r.path));
        let (dragged, into, into_files) = (target.clone(), target.clone(), target.clone());
        let soft = p.accent_soft;
        h_flex()
            .id(id)
            .when_some(dragged.filter(|t| !t.is_root()), |d, t| {
                d.on_drag(DraggedEntry(t), |d, _, _, cx| cx.new(|_| d.clone()))
            })
            .drag_over::<DraggedEntry>(move |s, _, _, _| s.bg(soft))
            .drag_over::<gpui::ExternalPaths>(move |s, _, _, _| s.bg(soft))
            .on_drop(cx.listener(move |v, d: &DraggedEntry, window, cx| {
                if let Some(into) = &into {
                    v.drop_entry(d, into, window, cx)
                }
            }))
            .on_drop(
                cx.listener(move |v, paths: &gpui::ExternalPaths, window, cx| {
                    if let Some(into) = &into_files {
                        v.upload_dropped(paths.paths(), into, window, cx)
                    }
                }),
            )
            .h(px(20.))
            .gap(px(4.))
            .pl(px(4. + 12. * r.depth as f32))
            .pr(px(6.))
            .rounded(px(4.))
            .cursor_pointer()
            .when(selected, |d| d.bg(p.selection))
            .when(!selected, |d| d.hover(|s| s.bg(p.surface_2)))
            .child(if r.dir {
                chevron(r.open, p).into_any_element()
            } else {
                div().w(px(10.)).flex_none().into_any_element()
            })
            .child(kind_icon(r.dir, r.open, p))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .text_color(colour)
                    .child(r.name.clone()),
            )
            .when_some(r.mark, |d, m| {
                d.child(
                    div()
                        .text_size(px(10.5))
                        .text_color(colour)
                        .child(m.to_string()),
                )
            })
            .when(r.readonly, |d| {
                d.child(
                    svg()
                        .path(assets::icon("lock"))
                        .size(px(11.))
                        .flex_none()
                        .text_color(p.muted),
                )
            })
            .when_some(r.size, |d, n| {
                d.child(
                    div()
                        .flex_none()
                        .text_size(px(10.5))
                        .text_color(p.muted)
                        .child(crate::docker::bytes(n as f64)),
                )
            })
            .debug_selector({
                let path = r.path.clone();
                move || format!("tree-row-{path}")
            })
            .on_click(cx.listener(move |v, e: &gpui::ClickEvent, window, cx| {
                window.focus(&v.focus, cx);
                let m = e.modifiers();
                v.click_select(sel.clone(), m);
                if m.shift || toggles(m) {
                    cx.notify();
                    return;
                }
                if dir {
                    match project {
                        Some(i) => v.toggle(i, &path, cx),
                        None => v.toggle_machine(&path, cx),
                    }
                } else if e.click_count() >= 2 {
                    cx.emit(OpenFile {
                        root: sel.root.clone().unwrap_or_else(|| "/".into()),
                        path: path.clone(),
                    });
                }
                cx.notify();
            }))
            // A right-click selects the row, so it is clear what the menu
            // is about.
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(move |v, _, _, cx| {
                    // A right-click among the rows chosen keeps them.
                    if !v.is_chosen(&right) {
                        v.click_select(right.clone(), gpui::Modifiers::none());
                    }
                    cx.notify();
                }),
            )
            .context_menu(move |menu, window, cx| match &target {
                Some(t) => {
                    crate::ui::modal(cx);
                    let all = view
                        .upgrade()
                        .map(|v| v.read(cx).targets_for(t, cx))
                        .unwrap_or_default();
                    if all.len() > 1 {
                        many_menu(menu, &all, &view)
                    } else {
                        tree_menu(menu, t, &view, window, cx)
                    }
                }
                None => menu,
            })
    }
}

/// What a menu item has the tree say to the tab.
type Says = dyn Fn(&mut Context<ProjectView>);

/// What a name typed into the tree is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    File,
    Dir,
    Rename,
}

/// A name being typed into the tree, as VS Code's Explorer takes one: for a
/// file or folder new in a folder, its row among the folder's entries, or
/// for one renamed, in its place.
struct Naming {
    kind: Kind,
    /// What is renamed: its path as the tree names it, absolute, and
    /// whether it is a folder.
    renamed: Option<(String, String, bool)>,
    code: Code,
    /// The project it is in, or None for the machine's files.
    root: Option<String>,
    /// The folder, as the tree names it and absolute.
    at: String,
    folder: String,
    input: Entity<InputState>,
    checker: treeops::Checker,
    wrong: Option<String>,
    busy: bool,
    _sub: gpui::Subscription,
}

/// What a name typed does once taken: the path made, or why not.
type Making = std::pin::Pin<Box<dyn std::future::Future<Output = Result<String, String>>>>;

/// Where the row a name is typed in goes among a tree's rows: for
/// something new, among its folder's entries, a folder first and a file
/// after the folders, as VS Code places them; for a rename, in the place of
/// what is renamed. Its index, its depth, and whether it stands in for the
/// row there. root is the folder whose entries are at depth.
fn naming_place(
    rows: &[Row],
    n: &Naming,
    (root, depth): (&str, usize),
) -> Option<(usize, usize, bool)> {
    if let Some((path, _, _)) = &n.renamed {
        let i = rows.iter().position(|r| &r.path == path)?;
        return Some((i, rows[i].depth, true));
    }
    let (start, depth) = if n.at == root {
        (0, depth)
    } else {
        let i = rows.iter().position(|r| r.path == n.at)?;
        (i + 1, rows[i].depth + 1)
    };
    let mut i = start;
    if n.kind == Kind::File {
        while rows
            .get(i)
            .is_some_and(|r| r.depth > depth || (r.depth == depth && r.dir))
        {
            i += 1;
        }
    }
    Some((i, depth, false))
}

/// What is wrong with a name typed into the tree, under its field as VS
/// Code shows it, over the rows below and past the tree's edge if need be.
fn name_message(text: String, p: &Palette) -> impl IntoElement {
    div().absolute().left(px(-1.)).bottom(px(-1.)).child(
        gpui::deferred(
            gpui::anchored().anchor(gpui::Anchor::TopLeft).child(
                div().bg(p.bg).child(
                    div()
                        .debug_selector(|| "name-wrong".into())
                        .min_w(px(180.))
                        .max_w(px(360.))
                        .px(px(6.))
                        .py(px(4.))
                        .border_1()
                        .border_color(p.bad)
                        .bg(p.bad.opacity(0.08))
                        .text_size(px(11.5))
                        .text_color(p.text)
                        .child(text),
                ),
            ),
        )
        .with_priority(1),
    )
}

impl ProjectView {
    /// Opens a row in the tree to type a name in: for a file or folder new
    /// in the target's folder (a file's own), or the target's new name.
    fn start_naming(
        &mut self,
        kind: Kind,
        t: &Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rename = kind == Kind::Rename;
        let folder = if rename {
            treeops::parent_of(&t.abs)
        } else {
            t.folder()
        };
        let f = Target {
            dir: true,
            abs: folder.clone(),
            ..t.clone()
        };
        let at = if f.is_root() {
            String::new()
        } else {
            f.relative_to_tree()
        };
        // The folder is opened, so its row of the new one shows.
        match &t.root {
            Some(root) => {
                if let Some(i) = self.projects.iter().position(|p| &p.root == root) {
                    self.projects[i].open = true;
                }
                if !at.is_empty() {
                    self.expand(root, &at, cx);
                }
            }
            None => {
                let mut dir = String::new();
                for part in folder.split('/').filter(|s| !s.is_empty()) {
                    dir = format!("{dir}/{part}");
                    if !self.machine.expanded.contains(&dir) {
                        self.toggle_machine(&dir.clone(), cx);
                    }
                }
            }
        }
        let initial = if rename {
            t.name().to_string()
        } else {
            String::new()
        };
        let input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).default_value(initial.clone());
            s.set_selected_range(0..treeops::stem(&initial), cx);
            s
        });
        let sub = cx.subscribe_in(&input, window, |v, _, e: &InputEvent, window, cx| match e {
            InputEvent::Change => v.recheck_naming(cx),
            InputEvent::PressEnter { .. } => v.take_name(false, window, cx),
            InputEvent::Blur => v.take_name(true, window, cx),
            _ => {}
        });
        window.focus(&input.focus_handle(cx), cx);
        self.naming = Some(Naming {
            kind,
            renamed: rename.then(|| (t.relative_to_tree(), t.abs.clone(), t.dir)),
            code: t.code.clone(),
            root: t.root.clone(),
            at,
            checker: treeops::Checker::new(
                t.code.clone(),
                folder.clone(),
                rename.then(|| t.abs.clone()),
                !rename,
            ),
            folder,
            input,
            wrong: None,
            busy: false,
            _sub: sub,
        });
        self.reveal.set(true);
        cx.notify();
    }

    /// Checks the name typed as it stands.
    fn recheck_naming(&mut self, cx: &mut Context<Self>) {
        let Some(n) = &self.naming else {
            return;
        };
        let name = n.input.read(cx).value().trim().to_string();
        let checker = n.checker.clone();
        let view = cx.entity().downgrade();
        let wrong = checker.wrong(&name, cx, move |cx| {
            let _ = view.update(cx, |v, cx| v.recheck_naming(cx));
        });
        if let Some(n) = &mut self.naming {
            n.wrong = wrong;
        }
        cx.notify();
    }

    /// Lets the name typed go, the tree taking the keys again when asked.
    fn cancel_naming(&mut self, refocus: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.naming = None;
        if refocus {
            window.focus(&self.focus, cx);
        }
        cx.notify();
    }

    /// Takes the name typed, on Enter or as the field is left, as VS Code
    /// does: a name with nothing in it, or one left that cannot be taken,
    /// lets the row go; one that can makes the file or folder or renames,
    /// and what is made is selected, a file opened. Enter on a name that
    /// cannot be taken leaves it to be changed, as does an answer saying
    /// why it could not be.
    fn take_name(&mut self, left: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(n) = &mut self.naming else {
            return;
        };
        if n.busy {
            return;
        }
        let name = n.input.read(cx).value().trim().to_string();
        if name.is_empty() || (left && n.wrong.is_some()) {
            self.cancel_naming(!left, window, cx);
            return;
        }
        if n.wrong.is_some() {
            return;
        }
        let (code, folder) = (n.code.clone(), n.folder.clone());
        let making: Making = match (n.kind, &n.renamed) {
            (Kind::Rename, Some((_, from, _))) => {
                let (from, to) = (from.clone(), treeops::join(&folder, &name));
                if from == to {
                    self.cancel_naming(!left, window, cx);
                    return;
                }
                Box::pin(async move {
                    code.call("fs.rename", json!({ "from": from, "to": to }))
                        .await?;
                    Ok(to)
                })
            }
            (Kind::Dir, _) => {
                let path = treeops::place(&folder, &name);
                Box::pin(async move {
                    code.call("fs.mkdir", json!({ "path": path })).await?;
                    Ok(path)
                })
            }
            _ => {
                let path = treeops::place(&folder, &name);
                let parent = treeops::parent_of(&path);
                let way = (parent != treeops::place(&folder, "")).then_some(parent);
                Box::pin(async move {
                    if let Some(way) = way {
                        code.call("fs.mkdir", json!({ "path": way })).await?;
                    }
                    code.call("fs.create", json!({ "path": path })).await?;
                    Ok(path)
                })
            }
        };
        n.busy = true;
        let (opens, root) = (n.kind == Kind::File, n.root.clone());
        let (code, renamed) = (n.code.clone(), n.renamed.as_ref().map(|r| r.1.clone()));
        cx.spawn_in(window, async move |this, cx| {
            let made = making.await;
            let _ = this.update_in(cx, |v, window, cx| {
                match made {
                    Ok(path) => {
                        v.naming = None;
                        crate::filehistory::record(
                            match renamed {
                                Some(from) => crate::filehistory::Done::Moved {
                                    code,
                                    pairs: vec![(from, path.clone())],
                                },
                                None => crate::filehistory::Done::Made {
                                    code,
                                    paths: vec![path.clone()],
                                },
                            },
                            cx,
                        );
                        if !left {
                            window.focus(&v.focus, cx);
                        }
                        v.reveal(&path, cx);
                        if opens {
                            let within = root.as_deref().and_then(|r| {
                                path.strip_prefix(&format!("{}/", r.trim_end_matches('/')))
                                    .map(|p| (r.to_string(), p.to_string()))
                            });
                            let (root, path) = within.unwrap_or_else(|| ("/".into(), path));
                            cx.emit(OpenFile { root, path });
                        }
                    }
                    // Left, the row goes and the notification says why.
                    Err(e) if left => {
                        v.naming = None;
                        window.push_notification(
                            gpui_component::notification::Notification::error(e),
                            cx,
                        );
                    }
                    Err(e) => {
                        if let Some(n) = &mut v.naming {
                            n.busy = false;
                            n.wrong = Some(e);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The rows of one tree into the list, the row a name is typed in among
    /// them where it goes. tree is the project it is of (None for the
    /// machine's), its folder's path and its entries' depth; counts are the
    /// rows so far, where the selected one is, and the named one.
    fn add_rows(
        &self,
        mut list: gpui::Div,
        out: Vec<Row>,
        tree: (Option<&str>, &str, usize),
        counts: (&mut usize, &mut Option<usize>, &mut Option<usize>),
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let (root, top, depth) = tree;
        let (n, at, naming_at) = counts;
        let place = self
            .naming
            .as_ref()
            .filter(|m| m.root.as_deref() == root)
            .and_then(|m| naming_place(&out, m, (top, depth)));
        let len = out.len();
        for (k, r) in out.into_iter().enumerate() {
            if let Some((i, d, stands)) = place
                && i == k
            {
                *naming_at = Some(*n);
                *n += 1;
                list = list.child(self.naming_row(d, p, cx));
                if stands {
                    continue;
                }
            }
            if self.is_selected(&r) {
                *at = Some(*n);
            }
            *n += 1;
            list = list.child(self.row(r, p, cx));
        }
        if let Some((i, d, _)) = place
            && i == len
        {
            *naming_at = Some(*n);
            *n += 1;
            list = list.child(self.naming_row(d, p, cx));
        }
        list
    }

    /// The row a name is typed in: its icon, the field, and what is wrong
    /// with the name under it. Escape lets it go.
    fn naming_row(&self, depth: usize, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(n) = &self.naming else {
            return div().into_any_element();
        };
        let dir = match (n.kind, &n.renamed) {
            (Kind::Rename, Some((_, _, dir))) => *dir,
            (kind, _) => kind == Kind::Dir,
        };
        h_flex()
            .id("tree-naming")
            .debug_selector(|| "tree-naming".into())
            .h(px(20.))
            .gap(px(4.))
            .pl(px(4. + 12. * depth as f32))
            .pr(px(6.))
            .capture_key_down(cx.listener(|v, e: &gpui::KeyDownEvent, window, cx| {
                if e.keystroke.key == "escape" {
                    cx.stop_propagation();
                    v.cancel_naming(true, window, cx);
                }
            }))
            .child(div().w(px(10.)).flex_none())
            .child(kind_icon(dir, false, p))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h(px(20.))
                    .flex()
                    .items_center()
                    .rounded(px(3.))
                    .border_1()
                    .border_color(if n.wrong.is_some() { p.bad } else { p.accent })
                    .bg(p.bg)
                    .child(
                        Input::new(&n.input)
                            .appearance(false)
                            .xsmall()
                            .text_size(px(12.)),
                    )
                    .when_some(n.wrong.clone(), |d, e| d.child(name_message(e, p))),
            )
            .into_any_element()
    }
}

/// What New offers, as IntelliJ's New: a file, opened once made, and a
/// directory, each named in the tree.
fn new_items(menu: PopupMenu, t: &Target, view: &gpui::WeakEntity<ProjectView>) -> PopupMenu {
    let item = |label: &str, icon: &str, kind: Kind| {
        let (t, view) = (t.clone(), view.clone());
        PopupMenuItem::new(label.to_string())
            .icon(Icon::empty().path(assets::icon(icon)))
            .on_click(move |_, window, cx| {
                let _ = view.update(cx, |v, cx| v.start_naming(kind, &t, window, cx));
            })
    };
    menu.item(item("File", "file", Kind::File))
        .item(item("Directory", "folder", Kind::Dir))
}

/// The Project window's menu for a file or folder, as IntelliJ's: making,
/// clipboard, paths, renaming and the trash, finding in a folder, and git.
fn tree_menu(
    menu: PopupMenu,
    t: &Target,
    view: &gpui::WeakEntity<ProjectView>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let item = |label: &str, t: &Target, f: fn(&Target, &mut Window, &mut gpui::App)| {
        let t = t.clone();
        PopupMenuItem::new(label.to_string()).on_click(move |_, window, cx| f(&t, window, cx))
    };
    let rename = {
        let (t, view) = (t.clone(), view.clone());
        PopupMenuItem::new("Rename…").on_click(move |_, window, cx| {
            let _ = view.update(cx, |v, cx| v.start_naming(Kind::Rename, &t, window, cx));
        })
    };
    // Copy… or Move…, then the thing selected where it went.
    let sent = |label: &str, op: crate::transfer::Op| {
        let (t, view) = (t.clone(), view.clone());
        PopupMenuItem::new(label.to_string()).on_click(move |_, window, cx| {
            let view = view.clone();
            crate::transfer::ask(op, &t, window, cx, move |abs, _, cx| {
                let _ = view.update(cx, |v, cx| v.reveal(&abs, cx));
            })
        })
    };
    let take = |label: &str, cut: bool| {
        let (t, view) = (t.clone(), view.clone());
        PopupMenuItem::new(label.to_string()).on_click(move |_, _, cx| {
            let taken = Taken {
                code: t.code.clone(),
                paths: vec![t.abs.clone()],
                cut,
            };
            let _ = view.update(cx, |v, _| v.taken = Some(taken));
        })
    };
    let taken = view.upgrade().and_then(|v| v.read(cx).taken.clone());
    let paste = {
        let t = t.clone();
        let view = view.clone();
        PopupMenuItem::new("Paste")
            .disabled(taken.is_none())
            .on_click(move |_, window, cx| {
                let Some(taken) = view.upgrade().and_then(|v| v.read(cx).taken.clone()) else {
                    return;
                };
                treeops::paste(&taken, &t, window, cx);
                // What was cut is moved once; what was copied can be pasted
                // again.
                if taken.cut {
                    let _ = view.update(cx, |v, _| v.taken = None);
                }
            })
    };
    let copy_path = |label: &str, text: String| {
        PopupMenuItem::new(label.to_string())
            .on_click(move |_, _, cx| treeops::copy(text.clone(), cx))
    };
    let find = |label: &str, replace: bool| {
        let (t, view) = (t.clone(), view.clone());
        let root = t.root.clone();
        PopupMenuItem::new(label.to_string())
            .disabled(root.is_none())
            .on_click(move |_, _, cx| {
                let Some(root) = t.root.clone() else { return };
                let dir = Target {
                    dir: true,
                    abs: t.folder(),
                    ..t.clone()
                }
                .relative();
                let scope = if t.folder() == root {
                    FindScope::Project(root)
                } else {
                    FindScope::Folder { root, dir }
                };
                let _ = view.update(cx, |_, cx| cx.emit(FindIn { scope, replace }));
            })
    };
    let is_root = t.is_root();
    let in_project = t.root.is_some();
    let (mark, exec, repo) = view
        .upgrade()
        .map(|v| v.read(cx).about(t))
        .unwrap_or_default();
    // The folder the file's connection is in, and its path from there.
    let root = t.root.clone().unwrap_or_else(|| "/".into());
    let path = t.relative();
    let emit = |label: &str, e: Box<Says>| {
        let view = view.clone();
        let e: Rc<Says> = e.into();
        PopupMenuItem::new(label.to_string()).on_click(move |_, _, cx| {
            let e = e.clone();
            let _ = view.update(cx, move |_, cx| e(cx));
        })
    };
    let mut menu = menu;
    // The machine's folders: shown from, and pinned to the places.
    if t.dir && !in_project {
        let pinned = view
            .upgrade()
            .is_some_and(|v| v.read(cx).pinned.contains(&t.abs));
        let (here, pin) = (t.abs.clone(), t.abs.clone());
        let (v1, v2) = (view.clone(), view.clone());
        menu = menu
            .item(
                PopupMenuItem::new("Show Here").on_click(move |_, window, cx| {
                    let _ = v1.update(cx, |v, cx| v.show_here(&here, Some(window), cx));
                }),
            )
            .item(
                PopupMenuItem::new(if pinned {
                    "Unpin from Places"
                } else {
                    "Pin to Places"
                })
                .on_click(move |_, _, cx| {
                    let _ = v2.update(cx, |v, cx| v.pin(&pin, !pinned, cx));
                }),
            )
            .separator();
    }
    if !t.dir {
        let (r, p) = (root.clone(), path.clone());
        menu = menu.item(emit(
            "Open",
            Box::new(move |cx| {
                cx.emit(OpenFile {
                    root: r.clone(),
                    path: p.clone(),
                })
            }),
        ));
        // Open With: each way the file could be shown, the one it opens in
        // without asking marked.
        let (r, p, v, first) = (
            root.clone(),
            path.clone(),
            view.clone(),
            crate::viewer::opens_as(&t.abs),
        );
        let ways = crate::viewer::ways(&t.abs);
        menu = menu.submenu("Open With", window, cx, move |mut menu, _, _| {
            for way in ways.clone() {
                let (r, p, v) = (r.clone(), p.clone(), v.clone());
                menu = menu.item(
                    PopupMenuItem::new(way.name())
                        .checked(way == first)
                        .on_click(move |_, _, cx| {
                            let e = OpenWith {
                                root: r.clone(),
                                path: p.clone(),
                                way,
                            };
                            let _ = v.update(cx, |_, cx| cx.emit(e));
                        }),
                );
            }
            menu
        });
        if mark.is_some() {
            let (r, p) = (root.clone(), path.clone());
            menu = menu.item(emit(
                "Show Changes",
                Box::new(move |cx| cx.emit(ShowDiff(Spec::working(&r, &p)))),
            ));
        }
        menu = menu.separator();
    }
    let new = {
        let (t, view) = (t.clone(), view.clone());
        move |menu: PopupMenu, _: &mut Window, _: &mut Context<PopupMenu>| {
            new_items(menu, &t, &view)
        }
    };
    let mut menu = menu
        .submenu("New", window, cx, new)
        .separator()
        .item(take("Cut", true).disabled(is_root))
        .item(take("Copy", false))
        .item(paste)
        .separator()
        .item(copy_path("Copy Absolute Path", t.abs.clone()))
        .item(copy_path("Copy Path From Project Root", t.relative()).disabled(!in_project))
        .item(copy_path("Copy File Name", t.name().to_string()))
        .separator()
        .item(rename.disabled(is_root))
        .item(sent("Move…", crate::transfer::Op::Move).disabled(is_root))
        .item(sent("Copy…", crate::transfer::Op::Copy).disabled(is_root))
        .item(item("Delete…", t, treeops::trash).disabled(is_root))
        .separator()
        .item(find("Find in Folder…", false))
        .item(find("Replace in Folder…", true));
    if in_project {
        let abs = t.abs.clone();
        menu = menu.item(emit(
            "Reveal in Filesystem",
            Box::new(move |cx| cx.emit(ShowInFilesystem(abs.clone()))),
        ));
    }
    if !t.dir {
        let (r, abs) = (root.clone(), t.abs.clone());
        let (cr, cp) = (root.clone(), path.clone());
        let view_c = view.clone();
        menu = menu
            .separator()
            .submenu("Compare", window, cx, move |menu, _, _| {
                let (r, abs) = (r.clone(), abs.clone());
                let (cr, cp, view) = (cr.clone(), cp.clone(), view_c.clone());
                let editor = view.clone();
                menu.item(
                    PopupMenuItem::new("Compare with Editor").on_click(move |_, _, cx| {
                        let e = CompareWithEditor {
                            root: r.clone(),
                            abs: abs.clone(),
                        };
                        let _ = editor.update(cx, |_, cx| cx.emit(e));
                    }),
                )
                .item({
                    let view = view.clone();
                    PopupMenuItem::new("Compare with Clipboard").on_click(move |_, window, cx| {
                        let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) else {
                            gpui_component::WindowExt::push_notification(
                                window,
                                gpui_component::notification::Notification::info(
                                    "The clipboard contains no text.",
                                ),
                                cx,
                            );
                            return;
                        };
                        let spec = Spec::compare(&cr, &cp, Other::Text(text));
                        let _ = view.update(cx, |_, cx| cx.emit(ShowDiff(spec)));
                    })
                })
            });
    }
    if in_project && repo {
        let t = t.clone();
        let view = view.clone();
        let (root, path) = (root.clone(), path.clone());
        menu = menu
            .separator()
            .submenu("Git", window, cx, move |menu, _, _| {
                git_menu(menu, &t, &view, &root, &path, mark)
            });
    }
    if !t.dir {
        let code = t.code.clone();
        let abs = t.abs.clone();
        menu = menu.item(
            PopupMenuItem::new(if exec {
                "Remove Executable Permission"
            } else {
                "Make Executable"
            })
            .on_click(move |_, window, cx| {
                treeops::run(
                    &code,
                    "fs.setMode",
                    json!({ "path": abs, "exec": !exec }),
                    window,
                    cx,
                )
            }),
        );
        let (code, abs) = (t.code.clone(), t.abs.clone());
        menu = menu.item(
            PopupMenuItem::new("File Properties…").on_click(move |_, window, cx| {
                crate::props::show(code.clone(), abs.clone(), window, cx)
            }),
        );
    }
    // This computer's files, up and down, and a terminal in the folder.
    {
        let upload = |label: &str, folder: bool| {
            let (t, view) = (t.clone(), view.clone());
            PopupMenuItem::new(label.to_string()).on_click(move |_, window, cx| {
                let view = view.clone();
                crate::updown::choose_and_upload(
                    t.code.clone(),
                    t.folder(),
                    folder,
                    window,
                    cx,
                    move |made, _, cx| {
                        if let Some(first) = made.first() {
                            let _ = view.update(cx, |v, cx| v.reveal(first, cx));
                        }
                    },
                )
            })
        };
        let down = {
            let t = t.clone();
            let many = t
                .root
                .as_deref()
                .and_then(|r| r.rsplit('/').next())
                .unwrap_or("files")
                .to_string();
            PopupMenuItem::new(format!("Download {}", t.name())).on_click(move |_, window, cx| {
                crate::updown::download(
                    t.code.clone(),
                    vec![(t.abs.clone(), t.dir)],
                    &many,
                    window,
                    cx,
                )
            })
        };
        let folder = t.folder();
        menu = menu
            .separator()
            .item(upload("Upload Files…", false))
            .item(upload("Upload Folder…", true))
            .item(down)
            .separator()
            .item(emit(
                "Open in Terminal",
                Box::new(move |cx| cx.emit(OpenInTerminal(folder.clone()))),
            ));
    }
    // The workspace's projects: a folder added, a project removed or moved.
    let ws = view.upgrade().map(|v| v.read(cx).workspace.clone());
    let change = |label: &str, change: treeops::Reorder| {
        let ws = ws.clone();
        PopupMenuItem::new(label.to_string()).on_click(move |_, window, cx| {
            if let Some(ws) = &ws {
                treeops::change_workspace(ws, change.clone(), window, cx);
            }
        })
    };
    if is_root {
        let root = t.abs.clone();
        menu = menu
            .separator()
            .item(change("Move Up", treeops::Reorder::Move(root.clone(), -1)))
            .item(change("Move Down", treeops::Reorder::Move(root.clone(), 1)))
            .item(change(
                "Remove from Workspace",
                treeops::Reorder::Remove(root),
            ))
            .item(item("Trust This Folder", t, treeops::trust));
    } else if t.dir {
        menu = menu.separator().item(change(
            "Add to Workspace",
            treeops::Reorder::Add(t.abs.clone()),
        ));
    }
    menu
}

/// The menu for several rows chosen: what applies to them all, and
/// Compare Files for two files.
fn many_menu(menu: PopupMenu, all: &[Target], view: &gpui::WeakEntity<ProjectView>) -> PopupMenu {
    let movable: Vec<Target> = all.iter().filter(|t| !t.is_root()).cloned().collect();
    let take = |label: &str, cut: bool| {
        let (all, view) = (all.to_vec(), view.clone());
        let list: Vec<Target> = all.into_iter().filter(|t| !(cut && t.is_root())).collect();
        PopupMenuItem::new(label.to_string())
            .disabled(list.is_empty())
            .on_click(move |_, _, cx| {
                if let Some(first) = list.first() {
                    let taken = Taken {
                        code: first.code.clone(),
                        paths: list.iter().map(|t| t.abs.clone()).collect(),
                        cut,
                    };
                    let _ = view.update(cx, |v, _| v.taken = Some(taken));
                }
            })
    };
    let paths = all
        .iter()
        .map(|t| t.abs.clone())
        .collect::<Vec<_>>()
        .join("\n");
    let files: Vec<&Target> = all.iter().filter(|t| !t.dir).collect();
    let compare = match files.as_slice() {
        [a, b] if all.len() == 2 => {
            let (root, path) = (b.root.clone().unwrap_or_else(|| "/".into()), b.relative());
            let other = Other::File {
                root: a.root.clone().unwrap_or_else(|| "/".into()),
                abs: a.abs.clone(),
            };
            let view = view.clone();
            Some(
                PopupMenuItem::new("Compare Files").on_click(move |_, _, cx| {
                    let spec = Spec::compare(&root, &path, other.clone());
                    let _ = view.update(cx, |_, cx| cx.emit(ShowDiff(spec)));
                }),
            )
        }
        _ => None,
    };
    let down = {
        let first = all[0].clone();
        let list: Vec<(String, bool)> = all.iter().map(|t| (t.abs.clone(), t.dir)).collect();
        let many = first
            .root
            .as_deref()
            .and_then(|r| r.rsplit('/').next())
            .unwrap_or("files")
            .to_string();
        PopupMenuItem::new(format!("Download {} Items", all.len())).on_click(
            move |_, window, cx| {
                crate::updown::download(first.code.clone(), list.clone(), &many, window, cx)
            },
        )
    };
    let mut menu = menu
        .item(take("Cut", true))
        .item(take("Copy", false))
        .item(
            PopupMenuItem::new("Copy Absolute Paths")
                .on_click(move |_, _, cx| treeops::copy(paths.clone(), cx)),
        )
        .separator()
        .item(
            PopupMenuItem::new(format!("Delete {} Items…", movable.len()))
                .disabled(movable.is_empty())
                .on_click(move |_, window, cx| treeops::trash_all(&movable, window, cx)),
        );
    if let Some(c) = compare {
        menu = menu.separator().item(c);
    }
    menu.separator().item(down)
}

/// IntelliJ's Git submenu for a file or folder: its history, comparing it
/// with a branch or a commit, ignoring and staging it, and rolling back
/// its changes.
fn git_menu(
    menu: PopupMenu,
    t: &Target,
    view: &gpui::WeakEntity<ProjectView>,
    root: &str,
    path: &str,
    mark: Option<char>,
) -> PopupMenu {
    let (r, p) = (root.to_string(), path.to_string());
    let history = {
        let view = view.clone();
        PopupMenuItem::new("Show History").on_click(move |_, _, cx| {
            let e = ShowHistory {
                root: r.clone(),
                path: p.clone(),
            };
            let _ = view.update(cx, |_, cx| cx.emit(e));
        })
    };
    let mut menu = menu.item(history);
    if !t.dir {
        let compare = |label: &str, branches: bool| {
            let (t, view) = (t.clone(), view.clone());
            let (root, path) = (root.to_string(), path.to_string());
            PopupMenuItem::new(label.to_string()).on_click(move |_, window, cx| {
                let (root, path, view) = (root.clone(), path.clone(), view.clone());
                let chosen = move |c: crate::pick::Choice, _: &mut Window, cx: &mut App| {
                    let spec = Spec::against(&root, &path, &c.value);
                    let _ = view.update(cx, |_, cx| cx.emit(ShowDiff(spec)));
                };
                if branches {
                    let call = t.code.call("git.branches", json!({ "repo": t.folder() }));
                    crate::pick::pick(
                        "Compare with Branch",
                        "No other branches.",
                        window,
                        cx,
                        async move { call.await.map(|b| branch_choices(&b)) },
                        chosen,
                    );
                } else {
                    let call = t.code.call("git.log", json!({ "path": t.abs, "max": 100 }));
                    crate::pick::pick(
                        "Compare with Revision",
                        "No commits changed this file.",
                        window,
                        cx,
                        async move { call.await.map(|l| revision_choices(&l)) },
                        chosen,
                    );
                }
            })
        };
        let annotate = {
            let view = view.clone();
            let (root, path) = (root.to_string(), path.to_string());
            PopupMenuItem::new("Annotate with Git Blame").on_click(move |_, _, cx| {
                let e = Annotate {
                    root: root.clone(),
                    path: path.clone(),
                };
                let _ = view.update(cx, |_, cx| cx.emit(e));
            })
        };
        menu = menu
            .item(annotate)
            .item(compare("Compare with Branch…", true))
            .item(compare("Compare with Revision…", false));
    }
    let untracked = mark == Some('A');
    menu = menu.separator().item({
        let t = t.clone();
        PopupMenuItem::new("Add to .gitignore")
            .disabled(t.is_root())
            .on_click(move |_, window, cx| treeops::ignore(&t, window, cx))
    });
    if mark.is_some() {
        let stage = t.clone();
        let roll = t.clone();
        menu = menu
            .separator()
            .item(
                PopupMenuItem::new("Stage")
                    .on_click(move |_, window, cx| treeops::stage(&stage, window, cx)),
            )
            .item(
                PopupMenuItem::new(if untracked {
                    "Delete Unversioned File…"
                } else {
                    "Rollback…"
                })
                .on_click(move |_, window, cx| treeops::rollback(&roll, window, cx)),
            );
    }
    menu
}

/// The branches a file may be compared with: every one but the current.
pub fn branch_choices(b: &Value) -> Vec<crate::pick::Choice> {
    let current = b["current"].as_str();
    let local = b["local"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|l| l["name"].as_str());
    let remote = b["remote"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str);
    local
        .chain(remote)
        .filter(|n| Some(*n) != current)
        .map(|n| crate::pick::Choice {
            label: n.to_string(),
            detail: None,
            value: n.to_string(),
        })
        .collect()
}

/// The commits that changed a file, newest first.
pub fn revision_choices(l: &Value) -> Vec<crate::pick::Choice> {
    l["commits"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            let hash = c["hash"].as_str()?;
            let short: String = hash.chars().take(8).collect();
            let subject = c["subject"].as_str().unwrap_or_default();
            Some(crate::pick::Choice {
                label: if subject.is_empty() {
                    short.clone()
                } else {
                    subject.to_string()
                },
                detail: Some(format!(
                    "{short} · {}",
                    c["author"].as_str().unwrap_or_default()
                )),
                value: hash.to_string(),
            })
        })
        .collect()
}

/// A box that scrolls its rows, which keep their own size however many
/// there are: a column the height of its content, inside the box.
pub fn scroll(id: &'static str, rows: gpui::Div) -> gpui::Stateful<gpui::Div> {
    div().id(id).overflow_y_scroll().child(rows)
}
