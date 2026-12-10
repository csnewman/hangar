//! An environment's tab, laid out as IntelliJ is: the environment's
//! toolbar, tool windows docked from stripes on either side, the editors
//! in the middle, and a status bar. Drawn to the design's environment tab.

use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    App, Context, DragMoveEvent, Entity, FocusHandle, Focusable, FontWeight, IntoElement,
    KeyBinding, ParentElement, Render, SharedString, Styled, Window, actions, div, prelude::*, px,
    relative, svg,
};
use gpui_component::Sizable;
use gpui_component::button::ButtonVariants;
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::menu::{ContextMenuExt, DropdownMenu, PopupMenuItem};
use gpui_component::{h_flex, v_flex};

use crate::api::{AgentSession, Client, Environment, TerminalSession};
use crate::assets;
use crate::commit::CommitView;
use crate::diff::{DiffView, ShowDiff, Spec};
use crate::docedit::{self, DocEditor};
use crate::docker::{DockerView, RunInTerminal};
use crate::envlogs::LogsView;
use crate::find::{FindView, OpenAt, Search};
use crate::findpop::{Done, FindPopup};
use crate::gitlog::GitView;
use crate::languages::{self, Languages};
use crate::layout::{self, Edge, Layout, Sizes};
use crate::lspedit;
use crate::model::{self, Card, Tone};
use crate::palette::{self, Palette};
use crate::place::PlaceConfig;
use crate::places::Places;
use crate::ports::PortsView;
use crate::problems::ProblemsView;
use crate::project::{OpenFile, ProjectView};
use crate::termview::{self, Signal, TerminalView};
use crate::tools::Stripes;
use crate::ui::{button, dot, primary, spark, tone};
use crate::workspace::Workspace;

pub use crate::tools::{Group, Slot, Tool};

impl Tool {
    /// Whether it shows what the environment's own services say, and so
    /// nothing while it is not running.
    fn needs_running(self) -> bool {
        matches!(
            self,
            Tool::Git
                | Tool::Find
                | Tool::Problems
                | Tool::Docker
                | Tool::Ports
                | Tool::Performance
        )
    }

    /// What it will hold, while the app cannot reach the environment's own
    /// services.
    fn waiting(self) -> &'static str {
        match self {
            Tool::Project => "Projects and their files.",
            Tool::Filesystem => "All files on the machine, from /.",
            Tool::Commit => "Changes to commit and push.",
            Tool::Structure => "Outline of the open file.",
            Tool::Terminal => "Terminal sessions, including those of coding agents.",
            Tool::Problems => "Diagnostics from language servers.",
            Tool::Git => "Branches, the commit graph and each commit's changes.",
            Tool::Docker => "Containers, their logs and images.",
            Tool::Find => "Search results across all projects.",
            Tool::Log => "Console and service logs.",
            Tool::Ports => "Listening ports and their addresses.",
            Tool::Performance => "Resource usage, processes and activity.",
            Tool::Agents => "",
        }
    }
}

/// A stripe's icon being dragged, and what is drawn under the pointer.
#[derive(Clone)]
pub struct DraggedTool(pub Tool);

/// An editor tab being dragged: its group, its place there, and its name.
#[derive(Clone)]
pub struct DraggedTab {
    right: bool,
    i: usize,
    title: String,
}

impl Render for DraggedTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette::of(cx);
        div()
            .px(px(12.))
            .py(px(5.))
            .rounded(px(4.))
            .bg(p.surface)
            .border_1()
            .border_color(p.border_strong)
            .shadow_md()
            .text_size(px(11.5))
            .text_color(p.text)
            .child(self.title.clone())
    }
}

/// A terminal's tab being dragged along the terminal's tabs.
#[derive(Clone)]
pub struct DraggedTerminal {
    i: usize,
    title: String,
}

impl Render for DraggedTerminal {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette::of(cx);
        let (fg, bg) = crate::termthemes::screen_colours(cx);
        div()
            .px(px(10.))
            .py(px(2.))
            .rounded(px(4.))
            .bg(bg)
            .border_1()
            .border_color(p.border_strong)
            .shadow_md()
            .text_size(px(11.5))
            .text_color(fg)
            .child(self.title.clone())
    }
}

impl Render for DraggedTool {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette::of(cx);
        div()
            .size(px(28.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .bg(p.surface)
            .border_1()
            .border_color(p.border_strong)
            .shadow_md()
            .child(
                svg()
                    .path(assets::icon(self.0.icon()))
                    .size(px(16.))
                    .text_color(p.accent),
            )
    }
}

actions!(
    env_tab,
    [
        ToggleProject,
        ToggleCommit,
        ToggleStructure,
        ToggleTerminal,
        ToggleProblems,
        ToggleGit,
        ToggleDocker,
        FindInFiles,
        ReplaceInFiles,
        CloseTab,
        ReopenClosedTab,
        GoToLine,
        FindUsages,
        ShowUsages,
        NextOccurrence,
        PreviousOccurrence,
        RenameSymbol,
        GoToImplementation,
        GoToTypeDeclaration,
        HideAllToolWindows,
        HideActiveToolWindow
    ]
);

/// Binds the tool windows' keys: IntelliJ's, Command on macOS and Alt
/// elsewhere.
pub fn bind_keys(cx: &mut App) {
    let ctx = Some("EnvTab");
    #[cfg(target_os = "macos")]
    let keys = [
        "cmd-1",
        "cmd-0",
        "cmd-7",
        "alt-f12",
        "cmd-6",
        "cmd-9",
        "cmd-8",
        "cmd-shift-f12",
    ];
    #[cfg(not(target_os = "macos"))]
    let keys = [
        "alt-1",
        "alt-0",
        "alt-7",
        "alt-f12",
        "alt-6",
        "alt-9",
        "alt-8",
        "ctrl-shift-f12",
    ];
    cx.bind_keys([
        KeyBinding::new(keys[0], ToggleProject, ctx),
        KeyBinding::new(keys[1], ToggleCommit, ctx),
        KeyBinding::new(keys[2], ToggleStructure, ctx),
        KeyBinding::new(keys[3], ToggleTerminal, ctx),
        KeyBinding::new(keys[4], ToggleProblems, ctx),
        KeyBinding::new(keys[5], ToggleGit, ctx),
        KeyBinding::new(keys[6], ToggleDocker, ctx),
        KeyBinding::new(keys[7], HideAllToolWindows, ctx),
        KeyBinding::new("shift-escape", HideActiveToolWindow, ctx),
    ]);
    // Find and replace as IntelliJ has them, in a file and in files. The
    // text fields' own context (gpui-component's "Input", the editor's
    // among them) binds Shift-Cmd-F to replacing in the field; bound here
    // after it, these take its place there too.
    let mac = cfg!(target_os = "macos");
    let (find_files, replace_files, replace) = if mac {
        ("cmd-shift-f", "cmd-shift-r", "cmd-r")
    } else {
        ("ctrl-shift-f", "ctrl-shift-r", "ctrl-r")
    };
    let input = Some("Input");
    let (close, reopen) = if mac {
        ("cmd-w", "cmd-shift-t")
    } else {
        ("ctrl-f4", "ctrl-shift-t")
    };
    let go_to_line = if mac { "cmd-l" } else { "ctrl-g" };
    let (show_usages, next, previous) = if mac {
        ("cmd-alt-f7", "cmd-alt-down", "cmd-alt-up")
    } else {
        ("ctrl-alt-f7", "ctrl-alt-down", "ctrl-alt-up")
    };
    let (implementation, type_declaration) = if mac {
        ("cmd-alt-b", "cmd-shift-b")
    } else {
        ("ctrl-alt-b", "ctrl-shift-b")
    };
    cx.bind_keys([
        KeyBinding::new(go_to_line, GoToLine, ctx),
        KeyBinding::new("alt-f7", FindUsages, ctx),
        KeyBinding::new("alt-f7", FindUsages, input),
        KeyBinding::new(show_usages, ShowUsages, ctx),
        KeyBinding::new(show_usages, ShowUsages, input),
        KeyBinding::new(next, NextOccurrence, ctx),
        KeyBinding::new(next, NextOccurrence, input),
        KeyBinding::new(previous, PreviousOccurrence, ctx),
        KeyBinding::new(previous, PreviousOccurrence, input),
        KeyBinding::new("shift-f6", RenameSymbol, ctx),
        KeyBinding::new("shift-f6", RenameSymbol, input),
        KeyBinding::new(implementation, GoToImplementation, ctx),
        KeyBinding::new(implementation, GoToImplementation, input),
        KeyBinding::new(type_declaration, GoToTypeDeclaration, ctx),
        KeyBinding::new(type_declaration, GoToTypeDeclaration, input),
        KeyBinding::new(go_to_line, GoToLine, input),
        KeyBinding::new(close, CloseTab, ctx),
        KeyBinding::new(reopen, ReopenClosedTab, ctx),
        KeyBinding::new(find_files, FindInFiles, ctx),
        KeyBinding::new(find_files, FindInFiles, input),
        KeyBinding::new(replace_files, ReplaceInFiles, ctx),
        KeyBinding::new(replace_files, ReplaceInFiles, input),
        KeyBinding::new(replace, gpui_component::input::Replace, input),
    ]);
}

/// A terminal tab's menu: a new session; closing this tab or the others,
/// which ends their sessions; moving it to the editor area.
fn terminal_tab_menu(
    menu: gpui_component::menu::PopupMenu,
    view: gpui::WeakEntity<EnvTab>,
    i: usize,
    only: bool,
) -> gpui_component::menu::PopupMenu {
    let on = |f: fn(&mut EnvTab, usize, &mut Window, &mut Context<EnvTab>)| {
        let view = view.clone();
        move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
            let _ = view.update(cx, |t, cx| f(t, i, window, cx));
        }
    };
    menu.item(
        PopupMenuItem::new("New Session")
            .on_click(on(|t, _, window, cx| t.new_terminal(window, cx))),
    )
    .separator()
    .item(
        PopupMenuItem::new("Close Tab")
            .on_click(on(|t, i, window, cx| t.close_terminal_tab(i, window, cx))),
    )
    .item(
        PopupMenuItem::new("Close Other Tabs")
            .disabled(only)
            .on_click(on(|t, i, window, cx| {
                t.close_other_terminal_tabs(i, window, cx)
            })),
    )
    .separator()
    .item(
        PopupMenuItem::new("Move to Editor")
            .on_click(on(|t, i, window, cx| t.terminal_to_editor(i, window, cx))),
    )
}

fn shortcut(t: Tool) -> Option<String> {
    let m = if cfg!(target_os = "macos") {
        "⌘"
    } else {
        "Alt+"
    };
    Some(match t {
        Tool::Project => format!("{m}1"),
        Tool::Commit => format!("{m}0"),
        Tool::Structure => format!("{m}7"),
        Tool::Terminal => if cfg!(target_os = "macos") {
            "⌥F12"
        } else {
            "Alt+F12"
        }
        .to_string(),
        Tool::Problems => format!("{m}6"),
        Tool::Git => format!("{m}9"),
        Tool::Docker => format!("{m}8"),
        Tool::Find => if cfg!(target_os = "macos") {
            "⌘⇧F"
        } else {
            "Ctrl+Shift+F"
        }
        .to_string(),
        _ => return None,
    })
}

/// What an environment's tab tells the window around it: the marks its
/// terminals put on its tab changed, or a program in one of its terminals
/// posted a notification.
#[derive(Debug, Clone, PartialEq)]
pub enum EnvSignal {
    Marks,
    Notification { title: String, body: String },
}

impl gpui::EventEmitter<EnvSignal> for EnvTab {}

pub struct EnvTab {
    places: Entity<Places>,
    place: String,
    env: String,
    focus: FocusHandle,
    /// The views drawing the tab's parts, made as they are first shown.
    parts: HashMap<Part, Entity<TabPart>>,
    /// The tool window open in each slot.
    open: HashMap<Slot, Tool>,
    /// The task, while it is being edited.
    task_edit: Option<Entity<InputState>>,
    /// The tool windows Hide All put away, to bring back.
    hidden: Option<HashMap<Slot, Tool>>,
    /// How long the way to the environment and back last took, in
    /// milliseconds, and what times it.
    /// The status bar's latency, which opens the connection's details.
    net: Entity<crate::netpanel::NetChip>,
    pinger: Option<gpui::Task<()>>,
    /// The editor tabs' sideways scroll, and the tab shown and the number
    /// of tabs when it was last scrolled into view.
    tab_scroll: gpui::ScrollHandle,
    tab_in_view: (Option<usize>, usize),
    /// Whether a stripe's icon is being dragged, which shows the right
    /// stripe even with nothing on it, to drop onto.
    dragging: bool,
    /// The tool window last opened, which Hide Active hides.
    last: Option<Tool>,
    /// The Terminal window's sessions.
    terms: Terms,
    /// The environment's projects and their Code connections, made when
    /// a window showing them is first shown on a running environment.
    workspace: Option<Entity<Workspace>>,
    /// The branch widget in the toolbar, with the workspace.
    branches: Option<Entity<crate::branches::BranchWidget>>,
    /// Whether the Commit window's message is to take the keys once the
    /// window is shown.
    focus_commit: bool,
    /// A comparison of branches the Commit window is to show once it is.
    pending_compare: Option<crate::branches::CompareBranch>,
    /// The desktop, asked for from a menu, to open as the tab is next drawn.
    pending_desktop: bool,
    /// The banners put away, by key, and the one whose files are listed.
    dismissed: std::collections::HashSet<String>,
    banner_files: Option<String>,
    /// The Project, Commit and Git windows, made when each is first shown.
    project: Option<Entity<ProjectView>>,
    /// The Filesystem window's tree: the machine's files.
    filesystem: Option<Entity<ProjectView>>,
    commit: Option<Entity<CommitView>>,
    git: Option<Entity<GitView>>,
    docker: Option<Entity<DockerView>>,
    logs: Option<Entity<LogsView>>,
    performance: Option<Entity<crate::perf::PerformanceView>>,
    ports: Option<Entity<PortsView>>,
    find: Option<Entity<FindView>>,
    structure: Option<Entity<crate::structure::StructureView>>,
    /// Find in Files' pop-up while it is open.
    find_popup: Option<Entity<FindPopup>>,
    find_sub: Option<gpui::Subscription>,
    /// A search to list in the Find window once it is made.
    pending_find: Option<Search>,
    /// A file's history asked for before the Git window was made.
    pending_history: Option<crate::project::ShowHistory>,
    /// A commit asked for before the Git window was made.
    pending_commit: Option<String>,
    /// Edits a language server asked for, made once a window is to hand.
    pending_edits: Vec<lsp_types::WorkspaceEdit>,
    /// What language servers had to tell, shown once a window is to hand.
    pending_messages: Vec<(u8, String)>,
    /// The status bar's language server chip, and what its panel asked.
    server_chip: Option<Entity<crate::lsppanel::ServerChip>>,
    pending_asks: Vec<crate::lsppanel::Ask>,
    /// A language server's usages to list in the Find window once it is
    /// made: what of, and each project's lines.
    pending_usages: Option<(String, crate::find::Lines)>,
    /// The search Find in Files last made, which it opens on.
    last_search: Option<Search>,
    problems: Option<Entity<ProblemsView>>,
    /// The language servers, made with the workspace.
    languages: Option<Entity<Languages>>,
    /// The files and diffs open in the editor group in use, and the one
    /// shown; its row of tabs is tab_scroll.
    files: Vec<Tab>,
    file: Option<usize>,
    /// The editors' other group, split beside the one in use, and whether
    /// it is on the right. Using it swaps the two.
    other: Option<EditorGroup>,
    other_right: bool,
    /// Whether the two groups are one over the other (Split Down) rather
    /// than side by side; the second is then the lower.
    split_down: bool,
    /// The tabs pinned, which stay first in their group and are left by
    /// Close Others and Close All but Pinned.
    pinned: std::collections::HashSet<gpui::EntityId>,
    /// Whether an editor tab is being dragged, for the drop zone that
    /// splits.
    dragging_tab: bool,
    /// The files closed, last last, to open again: each with the root it
    /// was opened from.
    closed: Vec<(String, String)>,
    /// A file to show in the Project window once it is made.
    pending_reveal: Option<String>,
    /// A path to show in the Filesystem window once it is made.
    pending_reveal_fs: Option<String>,
    subs: Vec<gpui::Subscription>,
}

/// Where the caret of the file shown is, for its language server: the
/// server, the file, the word there, and the params naming the place.
struct Caret {
    langs: Entity<Languages>,
    abs: String,
    word: String,
    params: serde_json::Value,
}

/// An editor tab: a file, or a file's diff.
/// A tab, for its menu: its place in its group, how many the group has,
/// whether the group is the right one, and whether there are two.
#[derive(Clone, Copy)]
struct TabAt {
    i: usize,
    count: usize,
    right: bool,
    split: bool,
    pinned: bool,
}

/// An editor group, as it is kept while the other is in use.
struct EditorGroup {
    files: Vec<Tab>,
    file: Option<usize>,
    tab_scroll: gpui::ScrollHandle,
    tab_in_view: (Option<usize>, usize),
}

impl EditorGroup {
    fn empty() -> Self {
        EditorGroup {
            files: vec![],
            file: None,
            tab_scroll: gpui::ScrollHandle::new(),
            tab_in_view: (None, 0),
        }
    }
}

#[derive(Clone)]
enum Tab {
    Doc(Entity<DocEditor>),
    Diff(Entity<DiffView>),
    /// A terminal session moved into the editor area.
    Term(Entity<TerminalView>),
    /// A file shown other than as text: a picture, its bytes, or a PDF or
    /// medium this computer's app opens.
    View(Entity<crate::viewer::FileViewer>),
    /// A container's log, followed, as the web's Show Logs opens it.
    Log(Entity<crate::dockerlog::ContainerLog>),
    /// The environment's Linux desktop.
    Desktop(Entity<crate::deskview::DesktopView>),
}

impl Tab {
    /// The file's absolute path.
    fn path(&self, cx: &App) -> String {
        match self {
            Tab::Doc(d) => d.read(cx).path().to_string(),
            Tab::Diff(d) => d.read(cx).spec().abs(),
            Tab::Term(_) | Tab::Log(_) | Tab::Desktop(_) => String::new(),
            Tab::View(v) => v.read(cx).path().to_string(),
        }
    }

    fn title(&self, cx: &App) -> String {
        match self {
            Tab::Doc(d) => {
                let path = d.read(cx).path();
                path.rsplit('/').next().unwrap_or(path).to_string()
            }
            Tab::Diff(d) => d.read(cx).title(),
            Tab::Term(t) => {
                let title = t.read(cx).title();
                if title.is_empty() {
                    "Terminal".into()
                } else {
                    title.to_string()
                }
            }
            Tab::View(v) => {
                let path = v.read(cx).path();
                path.rsplit('/').next().unwrap_or(path).to_string()
            }
            Tab::Log(l) => format!("Log: {}", l.read(cx).name()),
            Tab::Desktop(d) => d.read(cx).title(),
        }
    }

    /// Whether this shows what another tab at path does: the same file, or
    /// the same file's diff, or the very same terminal.
    fn twin_of(&self, other: &Tab, path: &str, cx: &App) -> bool {
        match (self, other) {
            (Tab::Term(a), Tab::Term(b)) => a == b,
            (Tab::Term(_), _) | (_, Tab::Term(_)) => false,
            (Tab::Log(a), Tab::Log(b)) => a == b,
            (Tab::Log(_), _) | (_, Tab::Log(_)) => false,
            (Tab::Desktop(a), Tab::Desktop(b)) => a == b,
            (Tab::Desktop(_), _) | (_, Tab::Desktop(_)) => false,
            (Tab::View(a), Tab::View(b)) => {
                let (a, b) = (a.read(cx), b.read(cx));
                a.path() == b.path() && a.view() == b.view()
            }
            (Tab::View(_), _) | (_, Tab::View(_)) => false,
            (a, b) => a.path(cx) == path && matches!(a, Tab::Doc(_)) == matches!(b, Tab::Doc(_)),
        }
    }

    /// What the tab shows, as pinning knows it.
    fn entity_id(&self) -> gpui::EntityId {
        match self {
            Tab::Doc(d) => d.entity_id(),
            Tab::Diff(d) => d.entity_id(),
            Tab::Term(t) => t.entity_id(),
            Tab::View(v) => v.entity_id(),
            Tab::Log(l) => l.entity_id(),
            Tab::Desktop(d) => d.entity_id(),
        }
    }

    fn focus_handle(&self, cx: &App) -> gpui::FocusHandle {
        match self {
            Tab::Doc(d) => d.focus_handle(cx),
            Tab::Diff(d) => d.focus_handle(cx),
            Tab::Term(t) => t.focus_handle(cx),
            Tab::View(v) => v.focus_handle(cx),
            Tab::Log(l) => l.focus_handle(cx),
            Tab::Desktop(d) => d.focus_handle(cx),
        }
    }

    fn element(&self, cx: &App) -> gpui::AnyElement {
        match self {
            Tab::Doc(d) => d.clone().into_any_element(),
            Tab::Diff(d) => d.clone().into_any_element(),
            Tab::Term(t) => cached(t.clone(), cx),
            Tab::View(v) => v.clone().into_any_element(),
            Tab::Log(l) => l.clone().into_any_element(),
            Tab::Desktop(d) => d.clone().into_any_element(),
        }
    }
}

/// The Terminal tool window's tabs: one per session, attached when first
/// shown.
#[derive(Default)]
struct Terms {
    /// Whether the environment's sessions have been asked for.
    listed: bool,
    tabs: Vec<TermTab>,
    active: Option<usize>,
    /// The sessions not open here, while the menu listing them is open.
    menu: Option<Vec<TerminalSession>>,
}

struct TermTab {
    /// The session's ID, until a new session's is known.
    session: Option<String>,
    title: String,
    view: Option<Entity<TerminalView>>,
    /// Whether its bell rang while it was not in front of the user.
    rang: bool,
}

impl TermTab {
    fn id(&self, cx: &App) -> Option<String> {
        self.session.clone().or_else(|| {
            self.view
                .as_ref()
                .and_then(|v| v.read(cx).session().map(str::to_string))
        })
    }

    fn label(&self, cx: &App) -> String {
        let title = self
            .view
            .as_ref()
            .map(|v| v.read(cx).title().to_string())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| self.title.clone());
        if title.is_empty() {
            "Terminal".into()
        } else {
            title
        }
    }
}

impl EnvTab {
    pub fn new(places: Entity<Places>, place: &str, env: &str, cx: &mut Context<Self>) -> Self {
        cx.observe(&places, |_, _, cx| cx.notify()).detach();
        let place_name = places
            .read(cx)
            .get(place)
            .map_or_else(|| place.to_string(), |(c, _)| c.name.clone());
        let open = HashMap::from([
            (Slot::Left, Tool::Project),
            (Slot::Bottom, Tool::Terminal),
            (Slot::Right, Tool::Agents),
        ]);
        EnvTab {
            places,
            place: place.into(),
            env: env.into(),
            focus: cx.focus_handle(),
            parts: HashMap::new(),
            open,
            task_edit: None,
            hidden: None,
            net: cx.new(|_| crate::netpanel::NetChip::new(place, &place_name, env)),
            pinger: None,
            tab_scroll: gpui::ScrollHandle::new(),
            tab_in_view: (None, 0),
            dragging: false,
            last: None,
            terms: Terms::default(),
            workspace: None,
            branches: None,
            focus_commit: false,
            pending_compare: None,
            pending_desktop: false,
            dismissed: Default::default(),
            banner_files: None,
            project: None,
            filesystem: None,
            commit: None,
            git: None,
            docker: None,
            logs: None,
            performance: None,
            ports: None,
            find: None,
            structure: None,
            find_popup: None,
            find_sub: None,
            pending_find: None,
            pending_history: None,
            pending_commit: None,
            pending_edits: Vec::new(),
            pending_messages: Vec::new(),
            server_chip: None,
            pending_asks: Vec::new(),
            pending_usages: None,
            last_search: None,
            problems: None,
            languages: None,
            files: vec![],
            file: None,
            closed: vec![],
            other: None,
            other_right: true,
            split_down: false,
            pinned: Default::default(),
            dragging_tab: false,
            pending_reveal: None,
            pending_reveal_fs: None,
            subs: vec![],
        }
    }

    /// Shows the Commit window, its message taking the keys, as the branch
    /// widget's Commit… does.
    pub fn open_commit(&mut self, cx: &mut Context<Self>) {
        if !self.is_open(Tool::Commit) {
            self.toggle(Tool::Commit, cx);
        }
        self.focus_commit = true;
        cx.notify();
    }

    pub fn branch_widget(&self) -> Option<Entity<crate::branches::BranchWidget>> {
        self.branches.clone()
    }

    pub fn is_open(&self, tool: Tool) -> bool {
        self.open.values().any(|t| *t == tool)
    }

    /// Opens a tool window in its slot, or closes it if it is open there.
    pub fn toggle(&mut self, tool: Tool, cx: &mut Context<Self>) {
        let slot = Layout::slot(tool, cx);
        if self.open.get(&slot) == Some(&tool) {
            self.open.remove(&slot);
        } else {
            self.open.insert(slot, tool);
            self.last = Some(tool);
            self.hidden = None;
        }
        cx.notify();
    }

    /// Puts every tool window away, leaving the editors the room, or brings
    /// back what it put away.
    pub fn hide_all(&mut self, cx: &mut Context<Self>) {
        if self.open.is_empty() {
            if let Some(h) = self.hidden.take() {
                self.open = h;
            }
        } else {
            self.hidden = Some(std::mem::take(&mut self.open));
        }
        cx.notify();
    }

    /// Moves a tool's icon into a stripe's group, before another of its
    /// tools or at its end; open, the tool window moves with it.
    pub fn move_tool(&mut self, t: Tool, to: Group, before: Option<Tool>, cx: &mut Context<Self>) {
        let was_open = self.is_open(t);
        Layout::arrange(cx, |s| {
            s.moved(t, to, before);
        });
        if was_open {
            self.open.retain(|_, x| *x != t);
            self.open.insert(to.slot(), t);
        }
        self.dragging = false;
        cx.notify();
    }

    /// Keeps each open tool window in the slot its stripe gives it, as a
    /// tool moved in another tab moves here too: one whose slot changed
    /// moves there, unless another is open there.
    fn settle(&mut self, stripes: &Stripes) {
        let fix = |open: &mut HashMap<Slot, Tool>| {
            let moved: Vec<(Slot, Tool)> = open
                .iter()
                .filter(|(s, t)| stripes.slot(**t) != **s)
                .map(|(s, t)| (*s, *t))
                .collect();
            for (s, t) in moved {
                open.remove(&s);
                open.entry(stripes.slot(t)).or_insert(t);
            }
        };
        fix(&mut self.open);
        if let Some(h) = self.hidden.as_mut() {
            fix(h);
        }
    }

    /// Hides the tool window last opened, if it is still open.
    pub fn hide_active(&mut self, cx: &mut Context<Self>) {
        if let Some(t) = self.last.take()
            && self.is_open(t)
        {
            self.open.retain(|_, x| *x != t);
            cx.notify();
        }
    }

    fn client(&self, cx: &App) -> Option<Client> {
        self.places.read(cx).client(&self.place)
    }

    /// Asks for the environment's sessions, once, opening a tab for each;
    /// with none, a new one starts.
    fn list_terminals(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.terms.listed {
            return;
        }
        let Some(client) = self.client(cx) else {
            return;
        };
        self.terms.listed = true;
        let env = self.env.clone();
        let task = cx.background_spawn(async move { client.terminals(&env) });
        cx.spawn_in(window, async move |this, cx| {
            let list = task.await;
            let _ = this.update_in(cx, |t, window, cx| match list {
                Ok(list) if !list.is_empty() => {
                    let kept = crate::kept::Kept::terminals(&t.place, &t.env, cx);
                    for s in crate::kept::ordered(list, &kept, |s| s.id.as_str()) {
                        // A session started here may be listed once it
                        // has attached.
                        if !t
                            .terms
                            .tabs
                            .iter()
                            .any(|x| x.id(cx).as_deref() == Some(s.id.as_str()))
                        {
                            t.terms.tabs.push(TermTab {
                                session: Some(s.id),
                                title: s.title,
                                view: None,
                                rang: false,
                            });
                        }
                    }
                    if t.terms.active.is_none() {
                        t.select_terminal(0, false, window, cx);
                    }
                    t.remember_terminals(cx);
                    cx.notify();
                }
                Ok(_) if t.terms.tabs.is_empty() => t.new_terminal(window, cx),
                Ok(_) => {}
                Err(_) => t.terms.listed = false,
            });
        })
        .detach();
    }

    /// Starts a new session in a tab of its own.
    pub fn new_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.new_session(None, None, window, cx)
    }

    /// Starts a new session in a tab of its own, in the Terminal window,
    /// in a folder or the environment's own, typing a command into it once
    /// it has started.
    pub fn new_session(
        &mut self,
        dir: Option<String>,
        run: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client(cx) else {
            return;
        };
        self.open
            .insert(Layout::slot(Tool::Terminal, cx), Tool::Terminal);
        let env = self.env.clone();
        let view = cx.new(|cx| {
            let mut v = match &dir {
                Some(dir) => TerminalView::starting_in(&client, &env, dir, cx),
                None => TerminalView::new(&client, &env, None, cx),
            };
            if let Some(run) = run {
                v.run_once_started(run);
            }
            v
        });
        self.follow_terminal(&view, window, cx);
        self.terms.tabs.push(TermTab {
            session: None,
            title: String::new(),
            view: Some(view),
            rang: false,
        });
        self.terms.menu = None;
        self.select_terminal(self.terms.tabs.len() - 1, true, window, cx);
    }

    /// Shows a session's tab, attaching to it the first time, and gives it
    /// the keyboard if focus says so.
    fn select_terminal(
        &mut self,
        i: usize,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client(cx) else {
            return;
        };
        let Some(tab) = self.terms.tabs.get(i) else {
            return;
        };
        if tab.view.is_none() {
            let (env, session) = (self.env.clone(), tab.session.clone());
            let view = cx.new(|cx| TerminalView::new(&client, &env, session.as_deref(), cx));
            self.follow_terminal(&view, window, cx);
            self.terms.tabs[i].view = Some(view);
        }
        self.terms.active = Some(i);
        self.terms.tabs[i].rang = false;
        if let Some(v) = self.terms.tabs[i].view.clone() {
            v.update(cx, |v, cx| v.seen(cx));
            if focus {
                window.focus(&v.focus_handle(cx), cx);
            }
        }
        cx.emit(EnvSignal::Marks);
        cx.notify();
    }

    /// Follows the links a terminal opens, and what it signals.
    fn follow_terminal(
        &mut self,
        view: &Entity<TerminalView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.subscribe_in(
            view,
            window,
            |t, _, e: &crate::termview::OpenLink, window, cx| t.follow_link(e, window, cx),
        )
        .detach();
        cx.subscribe_in(view, window, |t, view, e: &Signal, window, cx| {
            t.terminal_signal(view, e, window, cx)
        })
        .detach();
    }

    /// A terminal's bell marks its tab and, with the app behind others,
    /// bounces its Dock icon, as Ghostty's does; a notification its program
    /// posts goes to the window's, unless the terminal holds a coding
    /// agent's session, whose plugin says what it needs; a change in what
    /// its programs are doing redraws the marks, and in its title, session
    /// or state its tab, wherever it is.
    fn terminal_signal(
        &mut self,
        view: &Entity<TerminalView>,
        e: &Signal,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if *e == Signal::Shown {
            self.remember_terminals(cx);
            cx.notify();
            return;
        }
        let Some(i) = self
            .terms
            .tabs
            .iter()
            .position(|t| t.view.as_ref() == Some(view))
        else {
            return;
        };
        match e {
            Signal::Bell => {
                let t = crate::settings::Settings::get(cx).terminal;
                if t.bell_mark {
                    self.terms.tabs[i].rang = true;
                    cx.emit(EnvSignal::Marks);
                }
                if t.bell_bounce && !window.is_window_active() {
                    crate::dock::attention();
                }
                if t.bell_sound {
                    crate::dock::beep();
                }
            }
            Signal::Notification { title, body } => {
                if self.agent_in(i, cx) {
                    return;
                }
                cx.emit(EnvSignal::Notification {
                    title: title.clone(),
                    body: body.clone(),
                });
            }
            Signal::Status => cx.emit(EnvSignal::Marks),
            Signal::Shown => {}
        }
        cx.notify();
    }

    /// Moves a terminal's tab to another's place.
    fn move_terminal(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        let tabs = &mut self.terms.tabs;
        if from == to || from >= tabs.len() || to >= tabs.len() {
            return;
        }
        let tab = tabs.remove(from);
        tabs.insert(to, tab);
        self.terms.active = self.terms.active.map(|a| moved(a, from, to));
        self.remember_terminals(cx);
        cx.notify();
    }

    /// Tells its terminals and desktops whether each is in front of the
    /// person, front saying whether the tab itself is: the Terminal
    /// window's shown session while the window is open, and each editor
    /// group's shown tab. Out of sight, a terminal pauses in Low Data Mode
    /// and a desktop is sent no frames.
    pub fn sweep(&mut self, front: bool, cx: &mut Context<Self>) {
        let mut shown = std::collections::HashSet::new();
        if front {
            if self.is_open(Tool::Terminal)
                && let Some(v) = self.active_terminal()
            {
                shown.insert(v.entity_id());
            }
            if let Some(t) = self.file.and_then(|i| self.files.get(i)) {
                shown.insert(t.entity_id());
            }
            if let Some(g) = &self.other
                && let Some(t) = g.file.and_then(|i| g.files.get(i))
            {
                shown.insert(t.entity_id());
            }
        }
        let others = self.other.iter().flat_map(|g| g.files.iter());
        let tabs: Vec<Tab> = self.files.iter().chain(others).cloned().collect();
        let mut terminals: Vec<Entity<TerminalView>> = self
            .terms
            .tabs
            .iter()
            .filter_map(|t| t.view.clone())
            .collect();
        for t in &tabs {
            match t {
                Tab::Term(v) if !terminals.contains(v) => terminals.push(v.clone()),
                Tab::Desktop(d) => {
                    let s = shown.contains(&d.entity_id());
                    d.update(cx, |d, _| d.in_sight(s));
                }
                _ => {}
            }
        }
        for v in terminals {
            let s = shown.contains(&v.entity_id());
            v.update(cx, |v, cx| v.in_sight(s, cx));
        }
    }

    /// The terminal shown in the Terminal window, if any.
    pub fn active_terminal(&self) -> Option<Entity<TerminalView>> {
        self.terms
            .active
            .and_then(|i| self.terms.tabs.get(i))
            .and_then(|t| t.view.clone())
    }

    /// The terminal tabs' labels, and which is shown.
    pub fn terminal_tabs(&self, cx: &App) -> (Vec<String>, Option<usize>) {
        let labels = self.terms.tabs.iter().map(|t| t.label(cx)).collect();
        (labels, self.terms.active)
    }

    /// Shows a terminal tab, the Terminal window opened if it is closed.
    pub fn show_terminal_tab(
        &mut self,
        i: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if i >= self.terms.tabs.len() {
            return Err(format!("{} terminal tabs", self.terms.tabs.len()));
        }
        if !self.is_open(Tool::Terminal) {
            self.toggle(Tool::Terminal, cx);
        }
        self.select_terminal(i, true, window, cx);
        Ok(())
    }

    /// Whether a terminal tab holds a coding agent's session the plugin
    /// reports.
    fn agent_in(&self, i: usize, cx: &App) -> bool {
        self.terms
            .tabs
            .get(i)
            .and_then(|t| t.id(cx))
            .is_some_and(|id| self.agent_working(&id, cx))
    }

    /// Whether a coding agent's session the plugin reports is in a
    /// terminal session, and not ended.
    fn agent_working(&self, session: &str, cx: &App) -> bool {
        self.places
            .read(cx)
            .get(&self.place)
            .and_then(|(_, s)| s.environment(&self.env))
            .is_some_and(|e| {
                e.agents
                    .iter()
                    .any(|a| a.terminal.as_deref() == Some(session) && a.state != "ended")
            })
    }

    /// Keeps the order of the Terminal window's sessions, for the next run.
    fn remember_terminals(&self, cx: &mut Context<Self>) {
        let ids = self.terms.tabs.iter().filter_map(|t| t.id(cx)).collect();
        crate::kept::Kept::set_terminals(&self.place, &self.env, ids, cx);
    }

    /// Whether a terminal here wants the user: its bell rang unseen, or its
    /// program waits on them (OSC 7501), for the window's tab to say.
    pub fn needs_you(&self, cx: &App) -> bool {
        self.terms.tabs.iter().enumerate().any(|(i, t)| {
            t.rang
                || (t.view.as_ref().is_some_and(|v| {
                    v.read(cx)
                        .status()
                        .is_some_and(|s| s.state == crate::terminal::StatusState::Blocked)
                }) && !self.agent_in(i, cx))
        })
    }

    /// Follows a link opened in a terminal: a path into the editors at its
    /// line, an address on the machine itself to the environment's host for
    /// that port, and any other address in this computer's browser. A link
    /// whose text says something other than where it goes asks first.
    fn follow_link(
        &mut self,
        e: &crate::termview::OpenLink,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::terminal::LinkKind;
        match &e.link {
            LinkKind::Path { path, line, column } => {
                let ws = self.workspace.as_ref().map(|w| w.read(cx));
                let first = ws.and_then(|w| w.roots().into_iter().next());
                let home = ws.and_then(|w| w.home().map(str::to_string));
                let Some(abs) =
                    terminal_path(path, e.dir.as_deref().or(first.as_deref()), home.as_deref())
                else {
                    return;
                };
                let root = ws
                    .and_then(|w| w.project_of(&abs).map(|f| f.root.clone()))
                    .unwrap_or_else(|| "/".into());
                self.open_file_at(
                    &root,
                    &abs,
                    line.saturating_sub(1),
                    column.saturating_sub(1),
                    window,
                    cx,
                );
            }
            LinkKind::Url(url) => self.open_address(url, window, cx),
            LinkKind::Embedded { uri, text } if text.trim() == uri => {
                self.open_address(uri, window, cx)
            }
            LinkKind::Embedded { uri, text } => {
                let me = cx.entity().downgrade();
                let uri = uri.clone();
                crate::treeops::confirm(
                    &format!("Open {uri}?"),
                    &format!("The link text is “{}”.", text.trim()),
                    "Open",
                    window,
                    cx,
                    move |window, cx| {
                        let _ = me.update(cx, |t, cx| t.open_address(&uri, window, cx));
                    },
                );
            }
        }
    }

    /// Opens an address in this computer's browser. One on the machine
    /// itself (localhost and the like) is the environment's, so it goes to
    /// the environment's host for its port.
    fn open_address(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        use gpui_component::WindowExt;
        use gpui_component::notification::Notification;
        let Some((port, rest)) = crate::termview::local_port(url) else {
            cx.open_url(url);
            return;
        };
        let Some((server, short, suffix)) = self.hosts(cx) else {
            window.push_notification(
                Notification::error(
                    "This server has no public address for environment web servers.",
                ),
                cx,
            );
            return;
        };
        let label = (port != 80).then(|| port.to_string());
        let host = crate::ports::host_url(&server, label.as_deref(), &short, &suffix);
        cx.open_url(&format!("{host}{}", rest.trim_start_matches('/')));
    }

    /// What the environment's web servers' hosts are made of: the server's
    /// address, the environment's short ID and the server's suffix for
    /// them; None when the server has no such hosts.
    fn hosts(&self, cx: &App) -> Option<(String, String, String)> {
        let (config, state) = self.places.read(cx).get(&self.place)?;
        let suffix = state.me.as_ref()?.environment_host_suffix.clone()?;
        let short = state
            .environment(&self.env)
            .map(|e| e.short_id.clone())
            .unwrap_or_default();
        Some((config.url.clone(), short, suffix))
    }

    /// Opens a session's tab in the Terminal window, adding it if it is not
    /// open here.
    pub fn open_terminal(&mut self, session: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.open
            .insert(Layout::slot(Tool::Terminal, cx), Tool::Terminal);
        self.terms.listed = true;
        let i = match self
            .terms
            .tabs
            .iter()
            .position(|t| t.id(cx).as_deref() == Some(session))
        {
            Some(i) => i,
            None => {
                self.terms.tabs.push(TermTab {
                    session: Some(session.into()),
                    title: String::new(),
                    view: None,
                    rang: false,
                });
                self.terms.tabs.len() - 1
            }
        };
        self.terms.menu = None;
        self.select_terminal(i, true, window, cx);
    }

    /// Answers an asking agent session as pressing key in its terminal
    /// would: Claude Code's choices are numbered.
    pub fn answer(&mut self, agent: &str, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        let places = self.places.read(cx);
        let session = places
            .get(&self.place)
            .and_then(|(_, s)| s.environment(&self.env))
            .and_then(|e| e.agents.iter().find(|a| a.id == agent))
            .and_then(|a| a.terminal.clone());
        if let Some(session) = session {
            self.type_into(&session, key, window, cx);
        }
    }

    /// Opens a file in the editors, or shows it if it is open: its path
    /// from root, a project's or /.
    pub fn open_file(
        &mut self,
        root: &str,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let abs = if path.starts_with('/') {
            path.to_string()
        } else {
            format!("{}/{path}", root.trim_end_matches('/'))
        };
        let i = match self.files.iter().position(|f| match f {
            Tab::Doc(f) => {
                let f = f.read(cx);
                f.path() == abs || f.asked() == abs
            }
            Tab::View(v) => v.read(cx).path() == abs,
            Tab::Diff(_) | Tab::Term(_) | Tab::Log(_) | Tab::Desktop(_) => false,
        }) {
            Some(i) => i,
            None => {
                let tab = match crate::viewer::opens_as(&abs) {
                    crate::viewer::View::Text => match self.new_doc(root, &abs, window, cx) {
                        Some(view) => Tab::Doc(view),
                        None => return,
                    },
                    way => match self.new_viewer(&abs, way, cx) {
                        Some(v) => Tab::View(v),
                        None => return,
                    },
                };
                self.files.push(tab);
                self.files.len() - 1
            }
        };
        self.show_file(i, window, cx);
    }

    /// Opens a file in a way chosen, as Open With does: as text, or in a
    /// viewer, a tab already showing it so used again.
    pub fn open_with(
        &mut self,
        root: &str,
        path: &str,
        way: crate::viewer::View,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::viewer::View;
        let abs = if path.starts_with('/') {
            path.to_string()
        } else {
            format!("{}/{path}", root.trim_end_matches('/'))
        };
        if way == View::Browser {
            return self.open_in_browser(&abs, window, cx);
        }
        let at = self.files.iter().position(|f| match (f, way) {
            (Tab::Doc(f), View::Text) => f.read(cx).path() == abs,
            (Tab::View(v), way) => {
                let v = v.read(cx);
                v.path() == abs && v.view() == way
            }
            _ => false,
        });
        let i = match at {
            Some(i) => i,
            None => {
                let tab = match way {
                    View::Text => match self.new_doc(root, &abs, window, cx) {
                        Some(view) => Tab::Doc(view),
                        None => return,
                    },
                    way => match self.new_viewer(&abs, way, cx) {
                        Some(v) => Tab::View(v),
                        None => return,
                    },
                };
                self.files.push(tab);
                self.files.len() - 1
            }
        };
        self.show_file(i, window, cx);
    }

    /// Shows an HTML file in this computer's browser, as IntelliJ's Open in
    /// Browser: from the Code service's preview server, on the environment's
    /// numbered host.
    pub fn open_in_browser(&mut self, abs: &str, window: &mut Window, cx: &mut Context<Self>) {
        use gpui_component::WindowExt;
        use gpui_component::notification::Notification;
        let Some((server, short, suffix)) = self.hosts(cx) else {
            window.push_notification(
                Notification::error(
                    "This server has no public address for environment web servers.",
                ),
                cx,
            );
            return;
        };
        let Some(code) = self.code_for(abs, cx) else {
            return;
        };
        let call = code.call("preview.start", serde_json::json!({}));
        let abs = abs.to_string();
        cx.spawn_in(window, async move |_, cx| {
            let got = call.await;
            let _ = cx.update(|window, cx| match got {
                Ok(v) => {
                    let port = v["port"].as_u64().unwrap_or(0).to_string();
                    let secret = v["secret"].as_str().unwrap_or_default();
                    let host = crate::ports::host_url(&server, Some(&port), &short, &suffix);
                    cx.open_url(&crate::viewer::preview_url(&host, secret, &abs));
                }
                Err(e) => window.push_notification(Notification::error(e), cx),
            });
        })
        .detach();
    }

    /// A viewer on a file, through the connection that reaches it.
    fn new_viewer(
        &mut self,
        abs: &str,
        way: crate::viewer::View,
        cx: &mut Context<Self>,
    ) -> Option<Entity<crate::viewer::FileViewer>> {
        let code = self.code_for(abs, cx)?;
        let view = cx.new(|cx| crate::viewer::FileViewer::new(code, abs, way, cx));
        self.subs.push(cx.observe(&view, |_, _, cx| cx.notify()));
        Some(view)
    }

    /// Shows a file opened as text, found not to be, as its bytes in the
    /// same place.
    fn show_as_bytes(&mut self, doc: &Entity<DocEditor>, cx: &mut Context<Self>) {
        let Some(i) = self
            .files
            .iter()
            .position(|f| matches!(f, Tab::Doc(d) if d == doc))
        else {
            return;
        };
        let abs = doc.read(cx).path().to_string();
        let Some(view) = self.new_viewer(&abs, crate::viewer::View::Hex, cx) else {
            return;
        };
        let was = std::mem::replace(&mut self.files[i], Tab::View(view));
        self.drop_tab(was, cx);
        cx.notify();
    }

    /// An editor on a file, opened in its language server.
    fn new_doc(
        &mut self,
        root: &str,
        abs: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<DocEditor>> {
        let client = self.client(cx)?;
        let env = self.env.clone();
        // Shown to the others by the place's name for this user, in the
        // colour the web UI gives them.
        let me = self
            .places
            .read(cx)
            .get(&self.place)
            .and_then(|(_, st)| st.me.clone())
            .map(|m| {
                let colour = crate::presence::colour_for(&m.username).to_string();
                let name = if m.display_name.is_empty() {
                    m.username
                } else {
                    m.display_name
                };
                (name, colour)
            });
        let view = cx.new(|cx| DocEditor::new(&client, &env, root, abs, me, window, cx));
        self.subs.push(cx.observe(&view, |_, _, cx| cx.notify()));
        self.subs.push(
            cx.subscribe(&view, |t, _, e: &crate::blame::ShowCommit, cx| {
                t.show_commit(e.0.clone(), cx)
            }),
        );
        self.subs
            .push(cx.subscribe(&view, |t, doc, _: &docedit::NotText, cx| {
                t.show_as_bytes(&doc, cx)
            }));
        self.subs.push(cx.subscribe_in(
            &view,
            window,
            |t, _, e: &docedit::OpenInBrowser, window, cx| t.open_in_browser(&e.0, window, cx),
        ));
        self.subs.push(cx.subscribe_in(
            &view,
            window,
            |t, _, e: &crate::find::OpenAt, window, cx| {
                t.open_file_at(&e.root, &e.path, e.line, e.column, window, cx)
            },
        ));
        self.subs
            .push(cx.subscribe(&view, |t, _, e: &docedit::ShowInFind, cx| {
                t.show_in_find(e.0.clone(), e.1.clone(), cx)
            }));
        self.subs.push(cx.subscribe_in(
            &view,
            window,
            |t, _, e: &docedit::ShowChanges, window, cx| {
                let (root, path) = t.place_of(&e.0, cx);
                t.open_diff(Spec::working(&root, &path), window, cx)
            },
        ));
        self.attach_language(&view, cx);
        Some(view)
    }

    /// Every tab, in both groups.
    fn all_tabs(&self) -> impl Iterator<Item = &Tab> {
        self.files
            .iter()
            .chain(self.other.iter().flat_map(|g| g.files.iter()))
    }

    /// Whether the editors are split in two.
    pub fn split_in_two(&self) -> bool {
        self.other.is_some()
    }

    /// Whether the group in use is the right one.
    fn using_right(&self) -> bool {
        self.other.is_some() && !self.other_right
    }

    /// Makes the group on one side the one in use, as a click in it does.
    pub fn use_side(&mut self, right: bool, cx: &mut Context<Self>) {
        if self.other.is_some() && self.using_right() != right {
            self.swap_groups();
            cx.notify();
        }
    }

    fn swap_groups(&mut self) {
        let Some(other) = self.other.take() else {
            return;
        };
        let was = EditorGroup {
            files: std::mem::replace(&mut self.files, other.files),
            file: std::mem::replace(&mut self.file, other.file),
            tab_scroll: std::mem::replace(&mut self.tab_scroll, other.tab_scroll),
            tab_in_view: std::mem::replace(&mut self.tab_in_view, other.tab_in_view),
        };
        self.other = Some(was);
        self.other_right = !self.other_right;
    }

    /// Shows a tab in the other group, as IntelliJ's Split Right does, a
    /// group being made on the right if there is one; moved there, not
    /// copied, if asked. The other group is then the one in use.
    pub fn split(
        &mut self,
        i: usize,
        moved: bool,
        down: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.files.get(i).cloned() else {
            return;
        };
        let path = tab.path(cx);
        let tab = if moved {
            self.take_tab(i);
            tab
        } else {
            // A copy is an editor of its own on the same shared document,
            // unless the other group has the file already.
            match &tab {
                Tab::Doc(_) => {
                    let (root, _) = self.place_of(&path, cx);
                    let open = self.other.as_ref().is_some_and(|g| {
                        g.files
                            .iter()
                            .any(|f| matches!(f, Tab::Doc(_)) && f.path(cx) == path)
                    });
                    if open {
                        tab
                    } else {
                        match self.new_doc(&root, &path, window, cx) {
                            Some(d) => Tab::Doc(d),
                            None => return,
                        }
                    }
                }
                Tab::Diff(d) => {
                    let Some(ws) = self.workspace.clone() else {
                        return;
                    };
                    let spec = d.read(cx).spec().clone();
                    Tab::Diff(cx.new(|cx| DiffView::new(ws, spec, cx)))
                }
                // A session is shown once: it moves.
                Tab::Term(t) => {
                    let t = t.clone();
                    self.take_tab(i);
                    Tab::Term(t)
                }
                Tab::Log(l) => {
                    let l = l.clone();
                    self.take_tab(i);
                    Tab::Log(l)
                }
                Tab::Desktop(d) => {
                    let d = d.clone();
                    self.take_tab(i);
                    Tab::Desktop(d)
                }
                Tab::View(v) => {
                    let (abs, way) = (v.read(cx).path().to_string(), v.read(cx).view());
                    match self.new_viewer(&abs, way, cx) {
                        Some(v) => Tab::View(v),
                        None => return,
                    }
                }
            }
        };
        if self.other.is_none() {
            self.other = Some(EditorGroup::empty());
            self.other_right = true;
            self.split_down = down;
        }
        let emptied = self.files.is_empty();
        self.swap_groups();
        if emptied {
            // The group it was moved from had nothing else: it goes.
            self.other = None;
        }
        let at = match self
            .files
            .iter()
            .position(|f| f.twin_of(&tab, path.as_str(), cx))
        {
            Some(at) => {
                // Shown by a tab there already: this one is let go, unless
                // it is that very tab.
                let same = matches!((&tab, &self.files[at]), (Tab::Doc(a), Tab::Doc(b)) if a == b);
                if !same {
                    self.drop_tab(tab, cx);
                }
                at
            }
            None => {
                self.files.push(tab);
                self.files.len() - 1
            }
        };
        self.show_file(at, window, cx);
    }

    /// Gathers both groups' tabs into the one in use, as IntelliJ's Unsplit
    /// does; a file open in both is kept once.
    pub fn unsplit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(other) = self.other.take() else {
            return;
        };
        for tab in other.files {
            let path = tab.path(cx);
            let twin = self
                .files
                .iter()
                .any(|f| f.twin_of(&tab, path.as_str(), cx));
            if twin {
                self.drop_tab(tab, cx);
            } else {
                self.files.push(tab);
            }
        }
        if let Some(i) = self.file {
            self.show_file(i, window, cx);
        }
        cx.notify();
    }

    /// Moves a tab dropped in a group: before the tab at `at` or at the end;
    /// to its own group, it changes places there; with one group, dropped
    /// on the right, it splits.
    pub fn move_tab(
        &mut self,
        from: bool,
        i: usize,
        to: bool,
        at: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dragging_tab = false;
        if self.other.is_none() {
            if to && !from {
                return self.split(i, true, false, window, cx);
            }
            if from != to {
                return;
            }
        }
        self.use_side(from, cx);
        let Some(tab) = self.take_tab(i) else {
            return;
        };
        if from == to {
            let at = at
                .map(|a| if a > i { a - 1 } else { a })
                .unwrap_or(self.files.len())
                .min(self.files.len());
            self.files.insert(at, tab);
            return self.show_file(at, window, cx);
        }
        if self.files.is_empty() {
            // The group it left had nothing else: it goes.
            self.swap_groups();
            self.other = None;
        } else {
            self.use_side(to, cx);
        }
        let path = tab.path(cx);
        let twin = self
            .files
            .iter()
            .position(|f| f.twin_of(&tab, path.as_str(), cx));
        let shown = match twin {
            Some(t) => {
                self.drop_tab(tab, cx);
                t
            }
            None => {
                let at = at.unwrap_or(self.files.len()).min(self.files.len());
                self.files.insert(at, tab);
                at
            }
        };
        self.show_file(shown, window, cx);
    }

    /// Takes a tab out of the group in use, as moving it does: not closed.
    fn take_tab(&mut self, i: usize) -> Option<Tab> {
        if i >= self.files.len() {
            return None;
        }
        let tab = self.files.remove(i);
        self.file = match self.file {
            Some(a) if a == i => (!self.files.is_empty()).then(|| i.min(self.files.len() - 1)),
            Some(a) if a > i => Some(a - 1),
            a => a,
        };
        Some(tab)
    }

    /// Lets a tab go that another stands for, its file left open in its
    /// language server by that other.
    fn drop_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        if let (Tab::Doc(doc), Some(l)) = (tab, &self.languages) {
            let asked = doc.read(cx).asked().to_string();
            l.update(cx, |l, cx| l.close(&asked, cx));
        }
    }

    /// Opens a file in its language server, and gives its editor the
    /// diagnostics it has, hover and Go to Definition.
    fn attach_language(&mut self, doc: &Entity<DocEditor>, cx: &mut Context<Self>) {
        let Some(l) = self.languages.clone() else {
            return;
        };
        let abs = doc.read(cx).asked().to_string();
        let d = l.read(cx).diagnostics_of(&abs).to_vec();
        let weak = l.downgrade();
        let offered = lspedit::Offered::default();
        let seen = offered.clone();
        doc.update(cx, |v, cx| {
            v.set_diagnostics(d, cx);
            v.set_languages(weak, seen);
        });
        l.update(cx, |l, cx| l.open(&abs, cx));
        let tab = cx.entity().downgrade();
        let editor = doc.read(cx).editor().clone();
        let edits = tab.clone();
        lspedit::attach(
            &editor,
            lspedit::Providers {
                languages: l.downgrade(),
                abs,
                offered,
                apply: std::rc::Rc::new(move |edit, window, cx| {
                    let _ = edits.update(cx, |t, cx| {
                        t.apply_edits(crate::lspops::by_file(edit), window, cx)
                    });
                }),
            },
            move |abs, line, column, window, cx| {
                let _ = tab.update(cx, |t, cx| {
                    let (root, path) = t.place_of(&abs, cx);
                    t.open_file_at(&root, &path, line, column, window, cx)
                });
            },
            cx,
        );
    }

    /// A file's project root and its path there, or / and its absolute
    /// path for a file in none.
    fn place_of(&self, abs: &str, cx: &App) -> (String, String) {
        let project = self
            .workspace
            .as_ref()
            .and_then(|w| w.read(cx).project_of(abs).map(|f| f.root.clone()));
        match project {
            Some(root) => {
                let path = abs[root.trim_end_matches('/').len() + 1..].to_string();
                (root, path)
            }
            None => ("/".into(), abs.to_string()),
        }
    }

    /// Shows a diff in the diff tab, as IntelliJ's preview does: there is
    /// one, which each diff shown takes over.
    pub fn open_diff(&mut self, spec: Spec, window: &mut Window, cx: &mut Context<Self>) {
        let at = self.files.iter().position(|f| matches!(f, Tab::Diff(_)));
        if let Some(i) = at
            && let Tab::Diff(d) = &self.files[i]
            && d.read(cx).spec() == &spec
        {
            self.show_file(i, window, cx);
            return;
        }
        let Some(ws) = self.workspace.clone() else {
            return;
        };
        let tab = Tab::Diff(cx.new(|cx| DiffView::new(ws, spec, cx)));
        let i = match at {
            Some(i) => {
                self.files[i] = tab;
                i
            }
            None => {
                self.files.push(tab);
                self.files.len() - 1
            }
        };
        self.show_file(i, window, cx);
    }

    /// Shows the environment's desktop in an editor tab, the one it has if
    /// it has one.
    pub fn open_desktop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(i) = self.files.iter().position(|f| matches!(f, Tab::Desktop(_))) {
            self.show_file(i, window, cx);
            return;
        }
        let Some(client) = self.client(cx) else {
            return;
        };
        let env = self.env.clone();
        let view = cx.new(|cx| crate::deskview::DesktopView::new(client, &env, cx));
        self.files.push(Tab::Desktop(view));
        let i = self.files.len() - 1;
        self.show_file(i, window, cx);
    }

    /// Follows a container's log in an editor tab, the one it has if it
    /// has one.
    pub fn open_log(
        &mut self,
        id: String,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let at = self
            .files
            .iter()
            .position(|f| matches!(f, Tab::Log(l) if l.read(cx).following() == Some(id.as_str())));
        if let Some(i) = at {
            self.show_file(i, window, cx);
            return;
        }
        let Some(ws) = self.workspace.clone() else {
            return;
        };
        let log = cx.new(|cx| {
            let mut l = crate::dockerlog::ContainerLog::new(ws, "docker-log-tab", cx);
            l.follow(id, name, cx);
            l
        });
        self.files.push(Tab::Log(log));
        let i = self.files.len() - 1;
        self.show_file(i, window, cx);
    }

    /// Gives the keyboard to the file shown, as Escape in a tool window
    /// does.
    pub fn focus_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(f) = self.file.and_then(|i| self.files.get(i)) {
            window.focus(&f.focus_handle(cx), cx);
        }
    }

    fn show_file(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.file = Some(i);
        if let Some(f) = self.files.get(i) {
            window.focus(&f.focus_handle(cx), cx);
        }
        if crate::settings::Settings::get(cx).select_opened {
            self.select_opened(false, cx);
        }
        cx.notify();
    }

    /// Selects the file shown in the Project window, or in Filesystem when
    /// no project holds it; asked for, the window opens, else it is only
    /// selected there for when it is.
    pub fn select_opened(&mut self, asked: bool, cx: &mut Context<Self>) {
        let Some(abs) = self.active_file().map(|f| f.read(cx).path().to_string()) else {
            return;
        };
        if asked {
            return self.reveal_in_project(&abs, cx);
        }
        let in_project = self
            .workspace
            .as_ref()
            .is_some_and(|w| w.read(cx).project_of(&abs).is_some());
        let view = if in_project {
            self.project.clone()
        } else {
            self.filesystem.clone()
        };
        if let Some(v) = view {
            v.update(cx, |v, cx| v.reveal(&abs, cx));
        }
    }

    /// Closes a tab of the group in use; a terminal's session ends with
    /// it, unless the other group shows the same terminal.
    pub fn close_file(&mut self, i: usize, cx: &mut Context<Self>) {
        let session = match self.files.get(i) {
            Some(Tab::Term(v)) if !self.in_other_group(v.entity_id()) => {
                v.read(cx).session().map(str::to_string)
            }
            _ => None,
        };
        self.remove_file(i, cx);
        if let Some(session) = session {
            self.end_session(session, cx);
        }
    }

    /// Closes a tab as the user asks: a terminal a coding agent works in is
    /// closed, and its session ended, once they say so.
    fn close_file_asked(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Tab::Term(view)) = self.files.get(i).cloned() else {
            self.close_file(i, cx);
            return;
        };
        let working = view
            .read(cx)
            .session()
            .is_some_and(|s| self.agent_working(s, cx));
        if !working {
            self.close_file(i, cx);
            return;
        }
        let label = self.files[i].title(cx);
        let me = cx.entity().downgrade();
        crate::treeops::confirm(
            &format!("End {label}?"),
            "A coding agent is working in this session. Ending the session stops the agent.",
            "End Session",
            window,
            cx,
            move |_, cx| {
                let _ = me.update(cx, |t, cx| {
                    let at = t
                        .files
                        .iter()
                        .position(|f| matches!(f, Tab::Term(v) if v == &view));
                    if let Some(at) = at {
                        t.close_file(at, cx);
                    }
                });
            },
        );
    }

    /// Whether the other group has a tab of this view.
    fn in_other_group(&self, id: gpui::EntityId) -> bool {
        self.other
            .iter()
            .flat_map(|g| g.files.iter())
            .any(|f| f.entity_id() == id)
    }

    /// Takes a tab of the group in use away, leaving a terminal's session
    /// as it is: the terminal moves back to the Terminal window.
    fn remove_file(&mut self, i: usize, cx: &mut Context<Self>) {
        if i >= self.files.len() {
            return;
        }
        let id = self.files[i].entity_id();
        if !self.in_other_group(id) {
            self.pinned.remove(&id);
        }
        if let Tab::Doc(doc) = self.files.remove(i) {
            let abs = doc.read(cx).path().to_string();
            if let Some(l) = &self.languages {
                let asked = doc.read(cx).asked().to_string();
                l.update(cx, |l, cx| l.close(&asked, cx));
            }
            let root = self
                .workspace
                .as_ref()
                .and_then(|w| w.read(cx).project_of(&abs).map(|f| f.root.clone()))
                .unwrap_or_else(|| "/".into());
            self.closed.retain(|(_, a)| a != &abs);
            self.closed.push((root, abs));
            if self.closed.len() > 30 {
                self.closed.remove(0);
            }
        }
        self.file = match self.file {
            Some(a) if a == i => (!self.files.is_empty()).then(|| i.min(self.files.len() - 1)),
            Some(a) if a > i => Some(a - 1),
            a => a,
        };
        // A group whose last tab closes goes, the other taking its place.
        if self.files.is_empty() && self.other.is_some() {
            self.swap_groups();
            self.other = None;
        }
        cx.notify();
    }

    /// Closes every tab but those keep says to keep, as the tab menu's Close
    /// Others, Close Tabs to the Left or Right, and Close All do.
    pub fn close_tabs(&mut self, keep: impl Fn(usize) -> bool, cx: &mut Context<Self>) {
        for i in (0..self.files.len()).rev() {
            if !keep(i) {
                self.close_file(i, cx);
            }
        }
    }

    /// Closes the tabs of the group in use not kept, the pinned ones kept
    /// too.
    pub fn close_unpinned(&mut self, keep: impl Fn(usize) -> bool, cx: &mut Context<Self>) {
        let pinned: Vec<bool> = (0..self.files.len()).map(|j| self.is_pinned(j)).collect();
        self.close_tabs(|j| keep(j) || pinned[j], cx);
    }

    /// Whether a tab of the group in use is pinned.
    fn is_pinned(&self, i: usize) -> bool {
        self.files
            .get(i)
            .is_some_and(|f| self.pinned.contains(&f.entity_id()))
    }

    /// Pins a tab of the group in use, as IntelliJ's Pin Tab: it goes after
    /// the pinned tabs before it; unpinned, after those that stay pinned.
    pub fn pin_tab(&mut self, i: usize, pin: bool, cx: &mut Context<Self>) {
        let Some(id) = self.files.get(i).map(Tab::entity_id) else {
            return;
        };
        if pin {
            self.pinned.insert(id);
        } else {
            self.pinned.remove(&id);
        }
        let shown = self
            .file
            .and_then(|f| self.files.get(f))
            .map(Tab::entity_id);
        let tab = self.files.remove(i);
        let to = self
            .files
            .iter()
            .take_while(|f| self.pinned.contains(&f.entity_id()))
            .count();
        self.files.insert(to, tab);
        self.file = shown.and_then(|id| self.files.iter().position(|f| f.entity_id() == id));
        cx.notify();
    }

    /// Asks for a line, and a column after a colon, and puts the caret of
    /// the file shown there, as IntelliJ's Go to Line.
    pub fn go_to_line(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = self.active_file() else {
            return;
        };
        let (line, col) = doc.read(cx).position(cx);
        crate::treeops::ask_name(
            "Go to Line:Column",
            &format!("{line}:{col}"),
            window,
            cx,
            move |typed, window, cx| {
                if let Some((line, col)) = docedit::line_column(&typed) {
                    doc.update(cx, |d, cx| {
                        d.go_to(line - 1, col - 1, window, cx);
                        window.focus(&d.focus_handle(cx), cx);
                    });
                }
            },
        );
    }

    /// The file shown, its server, and where its caret is: the word there
    /// and the request params naming the place.
    fn at_caret(&self, cx: &App) -> Option<Caret> {
        use gpui_component::input::RopeExt;
        let doc = self.active_file()?;
        let langs = self.languages.clone()?;
        let abs = doc.read(cx).path().to_string();
        let (text, caret) = doc.read(cx).text_and_caret(cx);
        let word = crate::lspops::word_at(&text.to_string(), caret);
        let params = serde_json::json!({
            "textDocument": { "uri": languages::file_uri(&abs) },
            "position": text.offset_to_position(caret),
        });
        Some(Caret {
            langs,
            abs,
            word,
            params,
        })
    }

    /// The connection that reaches a file: its project's, else the editor
    /// folder's, which reads the whole machine.
    fn code_for(&self, abs: &str, cx: &App) -> Option<crate::code::Code> {
        let ws = self.workspace.as_ref()?.read(cx);
        ws.project_of(abs)
            .map(|f| f.code.clone())
            .or_else(|| ws.primary())
    }

    /// Reformats the file shown as its language server formats it
    /// (IntelliJ's Reformat Code), as one change, the caret kept on its line.
    pub fn reformat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(doc), Some(langs)) = (self.active_file(), self.languages.clone()) else {
            return;
        };
        let abs = doc.read(cx).path().to_string();
        let (line, column) = doc.read(cx).position(cx);
        let asked = langs.update(cx, |l, cx| {
            l.request(
                &abs,
                "textDocument/formatting",
                serde_json::json!({
                    "textDocument": { "uri": languages::file_uri(&abs) },
                    "options": { "tabSize": 4, "insertSpaces": true },
                }),
                cx,
            )
        });
        cx.spawn_in(window, async move |_, cx| {
            let edits = asked.await.and_then(|v| {
                serde_json::from_value::<Option<Vec<lsp_types::TextEdit>>>(v)
                    .map_err(|e| e.to_string())
            });
            let _ = cx.update(|window, cx| match edits {
                Ok(edits) => {
                    let text = doc.read(cx).text_and_caret(cx).0;
                    if let Some(change) =
                        crate::lspops::changeset(&text, &edits.unwrap_or_default())
                    {
                        doc.update(cx, |d, cx| {
                            d.apply_own(change, window, cx);
                            d.go_to(line.saturating_sub(1), column.saturating_sub(1), window, cx);
                        });
                    }
                }
                Err(e) => {
                    use gpui_component::WindowExt;
                    window.push_notification(
                        gpui_component::notification::Notification::error(format!(
                            "Reformat Code: {e}"
                        )),
                        cx,
                    );
                }
            });
        })
        .detach();
    }

    /// Lists every use of the symbol at the caret, as its language server
    /// finds them: in the Find window (IntelliJ's Find Usages, ⌥F7), or in
    /// a pop-up at the caret (Show Usages, ⌥⌘F7).
    pub fn find_usages(&mut self, popup: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Caret {
            langs,
            abs,
            word,
            mut params,
        }) = self.at_caret(cx)
        else {
            return;
        };
        params["context"] = serde_json::json!({ "includeDeclaration": true });
        let asked = langs.update(cx, |l, cx| {
            l.request(&abs, "textDocument/references", params, cx)
        });
        cx.spawn_in(window, async move |this, cx| {
            let found = asked.await.and_then(|v| {
                serde_json::from_value::<Option<Vec<lsp_types::Location>>>(v)
                    .map_err(|e| e.to_string())
            });
            let _ = this.update_in(cx, |t, window, cx| match found {
                Ok(l) => t.list_places(
                    format!("Usages of {word}"),
                    l.unwrap_or_default(),
                    popup,
                    window,
                    cx,
                ),
                Err(e) => {
                    use gpui_component::WindowExt;
                    window.push_notification(
                        gpui_component::notification::Notification::error(format!(
                            "Find Usages: {e}"
                        )),
                        cx,
                    );
                }
            });
        })
        .detach();
    }

    /// IntelliJ's Go to Implementation (⌥⌘B) and Type Declaration (⇧⌘B):
    /// asked of the file's server at the caret, one place opened, several
    /// listed in the Find window under what they are of.
    pub fn go_to_places(
        &mut self,
        method: &'static str,
        what: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Caret {
            langs,
            abs,
            word,
            params,
        }) = self.at_caret(cx)
        else {
            return;
        };
        let asked = langs.update(cx, |l, cx| l.request(&abs, method, params, cx));
        cx.spawn_in(window, async move |this, cx| {
            let found = asked.await.and_then(|v| {
                serde_json::from_value::<Option<lsp_types::GotoDefinitionResponse>>(v)
                    .map_err(|e| e.to_string())
            });
            let _ = this.update_in(cx, |t, window, cx| {
                use gpui_component::WindowExt;
                use gpui_component::notification::Notification;
                let places: Vec<lsp_types::Location> = match found {
                    Ok(r) => crate::lspedit::links(r)
                        .into_iter()
                        .map(|l| lsp_types::Location {
                            uri: l.target_uri,
                            range: l.target_selection_range,
                        })
                        .collect(),
                    Err(e) => {
                        window.push_notification(Notification::error(format!("{what}: {e}")), cx);
                        return;
                    }
                };
                match places.as_slice() {
                    [] => window.push_notification(
                        Notification::info(format!("No {} of {word}", what.to_lowercase())),
                        cx,
                    ),
                    [one] => {
                        if let Some(abs) = languages::uri_path(one.uri.as_str()) {
                            let (root, path) = t.place_of(&abs, cx);
                            let at = one.range.start;
                            t.open_file_at(&root, &path, at.line, at.character, window, cx);
                        }
                    }
                    _ => t.list_places(format!("{what} of {word}"), places, false, window, cx),
                }
            });
        })
        .detach();
    }

    /// Lists places under a title, each with its line's text: from its
    /// editor for a file open here, else read from disk. They go in the
    /// Find window, or in a pop-up at the caret.
    pub fn list_places(
        &mut self,
        title: String,
        found: Vec<lsp_types::Location>,
        popup: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open: HashMap<String, String> = self
            .files
            .iter()
            .filter_map(|f| match f {
                Tab::Doc(d) => {
                    let d = d.read(cx);
                    Some((d.path().to_string(), d.text_and_caret(cx).0.to_string()))
                }
                Tab::Diff(_) | Tab::Term(_) | Tab::View(_) | Tab::Log(_) | Tab::Desktop(_) => None,
            })
            .collect();
        cx.spawn_in(window, async move |this, cx| {
            let mut by_file: std::collections::BTreeMap<String, Vec<lsp_types::Range>> =
                Default::default();
            for l in found {
                if let Some(abs) = languages::uri_path(l.uri.as_str()) {
                    by_file.entry(abs).or_default().push(l.range);
                }
            }
            let mut by_root: std::collections::BTreeMap<String, Vec<crate::find::Match>> =
                Default::default();
            for (abs, mut ranges) in by_file {
                let text = match open.get(&abs) {
                    Some(t) => t.clone(),
                    None => {
                        let Ok(Some(code)) = this.update(cx, |t, cx| t.code_for(&abs, cx)) else {
                            continue;
                        };
                        match code
                            .call("fs.read", serde_json::json!({ "path": abs }))
                            .await
                        {
                            Ok(v) => v["text"].as_str().unwrap_or_default().to_string(),
                            Err(_) => continue,
                        }
                    }
                };
                let root = this
                    .update(cx, |t, cx| {
                        t.workspace
                            .as_ref()
                            .and_then(|w| w.read(cx).project_of(&abs).map(|f| f.root.clone()))
                    })
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| "/".into());
                let rel = abs
                    .strip_prefix(&format!("{}/", root.trim_end_matches('/')))
                    .unwrap_or(&abs)
                    .to_string();
                let lines: Vec<&str> = text.lines().collect();
                ranges.sort_by_key(|r| (r.start.line, r.start.character));
                for r in ranges {
                    let Some(line) = lines.get(r.start.line as usize) else {
                        continue;
                    };
                    let end = if r.end.line == r.start.line {
                        r.end.character as usize
                    } else {
                        line.encode_utf16().count()
                    };
                    by_root
                        .entry(root.clone())
                        .or_default()
                        .push(crate::find::Match {
                            path: rel.clone(),
                            line: r.start.line + 1,
                            text: line.to_string(),
                            ranges: vec![[r.start.character as usize, end]],
                        });
                }
            }
            let _ = this.update_in(cx, |t, window, cx| {
                let found: crate::find::Lines = by_root.into_iter().collect();
                if popup && let Some(doc) = t.active_file() {
                    doc.update(cx, |d, cx| d.show_places(title, found, window, cx));
                    return;
                }
                t.show_in_find(title, found, cx);
            });
        })
        .detach();
    }

    /// Lists places in the Find window under a title.
    fn show_in_find(&mut self, title: String, found: crate::find::Lines, cx: &mut Context<Self>) {
        if !self.is_open(Tool::Find) {
            self.toggle(Tool::Find, cx);
        }
        match &self.find {
            Some(f) => f.update(cx, |f, cx| f.show_usages(title, found, cx)),
            None => self.pending_usages = Some((title, found)),
        }
        cx.notify();
    }

    /// Opens the next match in the Find window, or the one before, as
    /// IntelliJ's Next and Previous Occurrence.
    fn occurrence(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(find) = self.find.clone() else {
            return;
        };
        if !find.update(cx, |f, cx| f.step(forward, cx)) {
            use gpui_component::WindowExt;
            window.push_notification(
                gpui_component::notification::Notification::info(if forward {
                    "No more matches"
                } else {
                    "No previous matches"
                }),
                cx,
            );
        }
    }

    /// Renames the symbol at the caret everywhere its language server finds
    /// it (IntelliJ's Rename, Shift-F6), asking the new name.
    pub fn rename_symbol(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Caret { word, .. }) = self.at_caret(cx) else {
            return;
        };
        if word.is_empty() {
            return;
        }
        let this = cx.entity().downgrade();
        crate::treeops::ask_name("Rename", &word, window, cx, move |name, window, cx| {
            let _ = this.update(cx, |t, cx| t.rename_to(name, window, cx));
        });
    }

    /// Renames the symbol at the caret to name, everywhere its language
    /// server finds it.
    pub fn rename_to(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Caret {
            langs, abs, params, ..
        }) = self.at_caret(cx)
        else {
            return;
        };
        let mut params = params;
        params["newName"] = name.into();
        let asked = langs.update(cx, |l, cx| {
            l.request(&abs, "textDocument/rename", params, cx)
        });
        cx.spawn_in(window, async move |this, cx| {
            let edit = asked.await.and_then(|v| {
                serde_json::from_value::<Option<lsp_types::WorkspaceEdit>>(v)
                    .map_err(|e| e.to_string())
            });
            let _ = this.update_in(cx, |t, window, cx| match edit {
                Ok(Some(edit)) => t.apply_edits(crate::lspops::by_file(edit), window, cx),
                Ok(None) => {}
                Err(e) => {
                    use gpui_component::WindowExt;
                    window.push_notification(
                        gpui_component::notification::Notification::error(format!("Rename: {e}")),
                        cx,
                    );
                }
            });
        })
        .detach();
    }

    /// Makes a language server's edits: in a file open here as the user's
    /// own change, undone with one Undo; in any other through its shared
    /// document.
    pub fn apply_edits(
        &mut self,
        files: std::collections::BTreeMap<String, Vec<lsp_types::TextEdit>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for (abs, edits) in files {
            let open = self.all_tabs().find_map(|f| match f {
                Tab::Doc(d) if d.read(cx).path() == abs => Some(d.clone()),
                _ => None,
            });
            match open {
                Some(doc) => {
                    let text = doc.read(cx).text_and_caret(cx).0;
                    if let Some(change) = crate::lspops::changeset(&text, &edits) {
                        doc.update(cx, |d, cx| d.apply_own(change, window, cx));
                    }
                }
                None => {
                    let Some(code) = self.code_for(&abs, cx) else {
                        continue;
                    };
                    let edit = crate::lspops::edit_closed(code, abs.clone(), edits);
                    cx.spawn_in(window, async move |_, cx| {
                        if let Err(e) = edit.await {
                            let _ = cx.update(|window, cx| {
                                use gpui_component::WindowExt;
                                window.push_notification(
                                    gpui_component::notification::Notification::error(format!(
                                        "Could not change {abs}: {e}"
                                    )),
                                    cx,
                                );
                            });
                        }
                    })
                    .detach();
                }
            }
        }
    }

    /// Opens the file last closed again, as IntelliJ's Reopen Closed Tab.
    pub fn reopen_closed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((root, abs)) = self.closed.pop() {
            self.open_file(&root, &abs, window, cx);
        }
    }

    /// Shows a file in the Project window, or in Filesystem when it is in
    /// no project, opening the window.
    pub fn reveal_in_project(&mut self, abs: &str, cx: &mut Context<Self>) {
        let in_project = self
            .workspace
            .as_ref()
            .is_some_and(|w| w.read(cx).project_of(abs).is_some());
        let tool = if in_project {
            Tool::Project
        } else {
            Tool::Filesystem
        };
        if !self.is_open(tool) {
            self.toggle(tool, cx);
        }
        let view = if in_project {
            &self.project
        } else {
            &self.filesystem
        };
        match view {
            Some(v) => {
                v.update(cx, |v, cx| v.reveal(abs, cx));
            }
            None => self.pending_reveal = Some(abs.to_string()),
        }
        cx.notify();
    }

    /// Shows a file or folder in the Filesystem window, opening it.
    pub fn reveal_in_filesystem(&mut self, abs: &str, cx: &mut Context<Self>) {
        if !self.is_open(Tool::Filesystem) {
            self.toggle(Tool::Filesystem, cx);
        }
        match &self.filesystem {
            Some(v) => {
                v.update(cx, |v, cx| v.reveal(abs, cx));
            }
            None => self.pending_reveal_fs = Some(abs.to_string()),
        }
        cx.notify();
    }

    /// The menu on an editor tab.
    fn tab_menu(
        menu: gpui_component::menu::PopupMenu,
        at: TabAt,
        abs: String,
        rel: String,
        tab: gpui::WeakEntity<Self>,
    ) -> gpui_component::menu::PopupMenu {
        use gpui_component::menu::PopupMenuItem;
        type Act = Rc<dyn Fn(&mut EnvTab, &mut Window, &mut Context<EnvTab>)>;
        let TabAt {
            i,
            count,
            right,
            split,
            pinned,
        } = at;
        // Each acts in the tab's group, which it makes the one in use.
        let on = |label: &str, f: Act| {
            let tab = tab.clone();
            PopupMenuItem::new(label.to_string()).on_click(move |_, window, cx| {
                let f = f.clone();
                let _ = tab.update(cx, |t, cx| {
                    t.use_side(right, cx);
                    f(t, window, cx)
                });
            })
        };
        let copy = |label: &str, text: String| {
            PopupMenuItem::new(label.to_string())
                .on_click(move |_, _, cx| crate::treeops::copy(text.clone(), cx))
        };
        let reveal = abs.clone();
        let reveal_fs = abs.clone();
        let close: Act = Rc::new(move |t, window, cx| t.close_file_asked(i, window, cx));
        menu.item(on("Close", close))
            .item(
                on(
                    "Close Others",
                    Rc::new(move |t, _, cx| t.close_unpinned(|j| j == i, cx)),
                )
                .disabled(count < 2),
            )
            .item(
                on(
                    "Close Tabs to the Left",
                    Rc::new(move |t, _, cx| t.close_unpinned(|j| j >= i, cx)),
                )
                .disabled(i == 0),
            )
            .item(
                on(
                    "Close Tabs to the Right",
                    Rc::new(move |t, _, cx| t.close_unpinned(|j| j <= i, cx)),
                )
                .disabled(i + 1 >= count),
            )
            .item(on(
                "Close All",
                Rc::new(|t, _, cx| t.close_tabs(|_| false, cx)),
            ))
            .item(on(
                "Close All but Pinned",
                Rc::new(|t, _, cx| t.close_unpinned(|_| false, cx)),
            ))
            .separator()
            .item(on(
                if pinned { "Unpin Tab" } else { "Pin Tab" },
                Rc::new(move |t, _, cx| t.pin_tab(i, !pinned, cx)),
            ))
            .separator()
            .item(on(
                "Reopen Closed Tab",
                Rc::new(|t, window, cx| t.reopen_closed(window, cx)),
            ))
            .separator()
            // IntelliJ's splitting: to the right while there is one group,
            // then between the two.
            .item(on(
                if split {
                    "Open in Opposite Group"
                } else {
                    "Split Right"
                },
                Rc::new(move |t, window, cx| t.split(i, false, false, window, cx)),
            ))
            .when(!split, |m| {
                m.item(on(
                    "Split Down",
                    Rc::new(move |t, window, cx| t.split(i, false, true, window, cx)),
                ))
            })
            .item(
                on(
                    if split {
                        "Move to Opposite Group"
                    } else {
                        "Split and Move Right"
                    },
                    Rc::new(move |t, window, cx| t.split(i, true, false, window, cx)),
                )
                .disabled(!split && count < 2),
            )
            .when(!split, |m| {
                m.item(
                    on(
                        "Split and Move Down",
                        Rc::new(move |t, window, cx| t.split(i, true, true, window, cx)),
                    )
                    .disabled(count < 2),
                )
            })
            .when(split, |m| {
                m.item(on(
                    "Unsplit",
                    Rc::new(|t, window, cx| t.unsplit(window, cx)),
                ))
            })
            .separator()
            // A terminal has no path; it can go back to the Terminal window.
            .map(|m| {
                if abs.is_empty() {
                    return m.item(on(
                        "Move to Terminal",
                        Rc::new(move |t, window, cx| t.terminal_to_window(i, window, cx)),
                    ));
                }
                m.item(copy("Copy Path", abs))
                    .item(copy("Copy Relative Path", rel))
                    .item(on(
                        "Reveal in Project",
                        Rc::new(move |t, _, cx| t.reveal_in_project(&reveal, cx)),
                    ))
                    .item(on(
                        "Reveal in Filesystem",
                        Rc::new(move |t, _, cx| t.reveal_in_filesystem(&reveal_fs, cx)),
                    ))
            })
    }

    /// The files open, by absolute path, and the one shown.
    pub fn open_files(&self, cx: &App) -> (Vec<String>, Option<usize>) {
        (self.files.iter().map(|f| f.path(cx)).collect(), self.file)
    }

    /// The editor of the file shown, when it is a file's.
    pub fn active_file(&self) -> Option<Entity<DocEditor>> {
        match self.file.and_then(|i| self.files.get(i)) {
            Some(Tab::Doc(d)) => Some(d.clone()),
            _ => None,
        }
    }

    /// The diff shown, when it is one.
    pub fn active_diff(&self) -> Option<Entity<DiffView>> {
        match self.file.and_then(|i| self.files.get(i)) {
            Some(Tab::Diff(d)) => Some(d.clone()),
            _ => None,
        }
    }

    /// The Project window's view, once it has been shown.
    pub fn project(&self) -> Option<Entity<ProjectView>> {
        self.project.clone()
    }

    /// Opens Find in Files' pop-up on a running environment, or brings it
    /// back to the front, its query taking what is typed.
    pub fn find_in_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_find(false, window, cx);
    }

    /// The same pop-up with a replacement, as IntelliJ's Replace in Files.
    pub fn replace_in_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_find(true, window, cx);
    }

    /// Find or Replace in Files on a folder, as the Project window's menu
    /// asks: the last search, looking there.
    pub fn find_in(
        &mut self,
        scope: crate::find::Scope,
        replace: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.find_popup.is_some() {
            self.close_find(window, cx);
        }
        let mut search = self.last_search.clone().unwrap_or_default();
        search.scope = scope;
        self.last_search = Some(search);
        self.open_find(replace, window, cx);
    }

    fn open_find(&mut self, replace: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(f) = &self.find_popup {
            f.update(cx, |f, cx| f.set_replacing(replace, cx));
            window.focus(&f.focus_handle(cx), cx);
            return;
        }
        let env = self
            .places
            .read(cx)
            .get(&self.place)
            .and_then(|(_, s)| s.environment(&self.env).cloned())
            .filter(|e| e.phase == "running");
        let Some(env) = env else {
            return;
        };
        let ws = self.workspace(&env, cx);
        let last = self.last_search.clone();
        let popup = cx.new(|cx| FindPopup::new(ws, last, replace, window, cx));
        self.find_sub = Some(
            cx.subscribe_in(&popup, window, |t, _, e: &Done, window, cx| {
                t.found(e, window, cx)
            }),
        );
        window.focus(&popup.focus_handle(cx), cx);
        self.find_popup = Some(popup);
        cx.notify();
    }

    /// Find in Files' pop-up, while it is open.
    pub fn find_popup(&self) -> Option<Entity<FindPopup>> {
        self.find_popup.clone()
    }

    /// Closes Find in Files' pop-up, keeping its search for next time.
    pub fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find_sub = None;
        if let Some(f) = self.find_popup.take()
            && let Ok(s) = f.read(cx).current(cx)
        {
            self.last_search = Some(s);
        }
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn found(&mut self, done: &Done, window: &mut Window, cx: &mut Context<Self>) {
        self.close_find(window, cx);
        match done {
            Done::Open(at) => self.open_file_at(&at.root, &at.path, at.line, at.column, window, cx),
            Done::ToWindow(search) => {
                if !self.is_open(Tool::Find) {
                    self.toggle(Tool::Find, cx);
                }
                self.pending_find = Some(search.clone());
            }
            Done::Close => {}
        }
    }

    /// The environment's projects, once a window showing them has been
    /// shown.
    pub fn current_workspace(&self) -> Option<Entity<Workspace>> {
        self.workspace.clone()
    }

    /// The language servers, once there is a workspace.
    pub fn languages(&self) -> Option<Entity<Languages>> {
        self.languages.clone()
    }

    /// The Find window's view, once it has been shown.
    pub fn find_view(&self) -> Option<Entity<FindView>> {
        self.find.clone()
    }

    /// Opens a file in the editors with the cursor at a 0-based line and
    /// UTF-16 column.
    pub fn open_file_at(
        &mut self,
        root: &str,
        path: &str,
        line: u32,
        column: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_file(root, path, window, cx);
        if let Some(f) = self.active_file() {
            f.update(cx, |f, cx| f.go_to(line, column, window, cx));
        }
    }

    /// What a Project or Filesystem window asks of the editors and the Git
    /// window: a diff, a comparison with the file shown, a file's history.
    fn follow_tree(
        &mut self,
        view: &Entity<ProjectView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.subs.push(cx.subscribe_in(
            view,
            window,
            |t, _, e: &crate::project::OpenWith, window, cx| {
                t.open_with(&e.root, &e.path, e.way, window, cx)
            },
        ));
        self.subs.push(
            cx.subscribe_in(view, window, |t, _, e: &ShowDiff, window, cx| {
                t.open_diff(e.0.clone(), window, cx)
            }),
        );
        self.subs.push(cx.subscribe_in(
            view,
            window,
            |t, _, e: &crate::project::CompareWithEditor, window, cx| {
                t.compare_with_editor(e, window, cx)
            },
        ));
        self.subs.push(cx.subscribe_in(
            view,
            window,
            |t, _, e: &crate::project::ShowHistory, _, cx| t.show_history(e.clone(), cx),
        ));
        self.subs.push(cx.subscribe_in(
            view,
            window,
            |t, _, e: &crate::project::Annotate, window, cx| t.annotate(e, window, cx),
        ));
        self.subs.push(cx.subscribe_in(
            view,
            window,
            |t, _, e: &crate::project::OpenInTerminal, window, cx| {
                t.new_session(Some(e.0.clone()), None, window, cx)
            },
        ));
    }

    /// Compares a file with the one shown in the editor: the file on the
    /// left, the editor's on the right.
    fn compare_with_editor(
        &mut self,
        e: &crate::project::CompareWithEditor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(shown) = self.active_file().map(|f| f.read(cx).path().to_string()) else {
            gpui_component::WindowExt::push_notification(
                window,
                gpui_component::notification::Notification::info("No file is open in the editor."),
                cx,
            );
            return;
        };
        let root = self
            .workspace
            .as_ref()
            .and_then(|ws| ws.read(cx).project_of(&shown).map(|f| f.root.clone()))
            .unwrap_or_else(|| "/".into());
        let path = shown
            .strip_prefix(&format!("{}/", root.trim_end_matches('/')))
            .unwrap_or(&shown)
            .to_string();
        let other = crate::diff::Other::File {
            root: e.root.clone(),
            abs: e.abs.clone(),
        };
        self.open_diff(Spec::compare(&root, &path, other), window, cx);
    }

    /// Shows a commit in the Git window, opening it: one an annotation
    /// names.
    fn show_commit(&mut self, hash: String, cx: &mut Context<Self>) {
        if !self.is_open(Tool::Git) {
            self.toggle(Tool::Git, cx);
        }
        match self.git.clone() {
            Some(view) => view.update(cx, |v, cx| v.select(hash, cx)),
            None => self.pending_commit = Some(hash),
        }
        cx.notify();
    }

    /// Opens a file annotated with git blame.
    fn annotate(
        &mut self,
        e: &crate::project::Annotate,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_file(&e.root, &e.path, window, cx);
        if let Some(f) = self.active_file() {
            f.update(cx, |f, cx| f.set_blame(true, cx));
        }
    }

    /// Shows a file's history in the Git window, opening it.
    fn show_history(&mut self, h: crate::project::ShowHistory, cx: &mut Context<Self>) {
        if !self.is_open(Tool::Git) {
            self.toggle(Tool::Git, cx);
        }
        match self.git.clone() {
            Some(view) => view.update(cx, |v, cx| v.show_history(&h.root, &h.path, cx)),
            None => self.pending_history = Some(h),
        }
        cx.notify();
    }

    /// The Git window's view, once it has been shown.
    pub fn git_view(&self) -> Option<Entity<GitView>> {
        self.git.clone()
    }

    /// The Commit window's view, once it has been shown.
    pub fn commit_view(&self) -> Option<Entity<CommitView>> {
        self.commit.clone()
    }

    /// The environment's workspace, connected the first time it is asked
    /// for.
    fn workspace(&mut self, env: &Environment, cx: &mut Context<Self>) -> Entity<Workspace> {
        if let Some(ws) = &self.workspace {
            return ws.clone();
        }
        let (places, place, id) = (self.places.clone(), self.place.clone(), self.env.clone());
        let editor = env.editor_path.clone().unwrap_or_default();
        let ws = cx.new(|cx| Workspace::new(places, &place, &id, &editor, cx));
        self.workspace = Some(ws.clone());
        // Spelling, as the person's Code settings say, for every editor.
        // The status bar says when the editor folder's connection is being
        // made again.
        self.subs.push(cx.observe(&ws, |t, ws, cx| {
            let why = match ws.read(cx).state() {
                crate::workspace::State::Reconnecting(why) => Some(why.clone()),
                _ => None,
            };
            t.net.update(cx, |n, cx| n.set_reconnecting(why, cx));
        }));
        self.subs
            .push(cx.subscribe(&ws, |_, _, e: &crate::workspace::Event, cx| {
                if let crate::workspace::Event::Heard {
                    root,
                    event,
                    params,
                } = e
                    && root == crate::workspace::PRIMARY
                    && event == "settings.changed"
                {
                    crate::spell::take_settings(params, cx);
                }
            }));
        if let Some(code) = ws.read(cx).primary() {
            let get = code.call("settings.get", serde_json::json!({}));
            cx.spawn(async move |_, cx| {
                if let Ok(s) = get.await {
                    cx.update(|cx| crate::spell::take_settings(&s, cx));
                }
            })
            .detach();
        }
        let branches = cx.new(|cx| crate::branches::BranchWidget::new(ws.clone(), cx));
        self.subs.push(
            cx.subscribe(&branches, |t, _, _: &crate::branches::OpenCommit, cx| {
                t.open_commit(cx)
            }),
        );
        self.subs.push(
            cx.subscribe(&branches, |t, _, e: &crate::branches::CompareBranch, cx| {
                t.pending_compare = Some(e.clone());
                if !t.is_open(Tool::Commit) {
                    t.toggle(Tool::Commit, cx);
                }
                cx.notify();
            }),
        );
        self.branches = Some(branches);
        self.pinger = Some(crate::latency::watch(
            ws.clone(),
            cx.entity().downgrade(),
            |t: &mut Self, ms, cx| {
                t.net.update(cx, |n, cx| n.timed(ms, cx));
            },
            cx,
        ));
        let langs = cx.new(|cx| Languages::new(ws.clone(), cx));
        self.subs
            .push(cx.subscribe(&langs, |t, l, e: &languages::Event, cx| {
                if let languages::Event::ApplyEdit(edit) = e {
                    t.pending_edits.push(edit.clone());
                    cx.notify();
                }
                if let languages::Event::Message(kind, text) = e {
                    t.pending_messages.push((*kind, text.clone()));
                    cx.notify();
                }
                if let languages::Event::Diagnostics(abs) = e {
                    // The stripes count the errors.
                    cx.notify();
                    let d = l.read(cx).diagnostics_of(abs).to_vec();
                    for f in t.all_tabs() {
                        if let Tab::Doc(doc) = f
                            && (doc.read(cx).path() == abs || doc.read(cx).asked() == abs)
                        {
                            doc.update(cx, |doc, cx| doc.set_diagnostics(d.clone(), cx));
                        }
                    }
                }
            }));
        let chip = cx.new(|cx| crate::lsppanel::ServerChip::new(langs.clone(), ws.clone(), cx));
        self.subs
            .push(cx.subscribe(&chip, |t, _, ask: &crate::lsppanel::Ask, cx| {
                t.pending_asks.push(ask.clone());
                cx.notify();
            }));
        self.server_chip = Some(chip);
        self.languages = Some(langs);
        // Files opened before there was a workspace.
        let docs: Vec<Tab> = self.all_tabs().cloned().collect();
        for f in docs {
            if let Tab::Doc(doc) = f {
                self.attach_language(&doc, cx);
            }
        }
        ws
    }

    /// Types into the terminal shown, as the user would.
    pub fn type_in_terminal(&mut self, text: &str, cx: &mut Context<Self>) {
        if let Some(v) = self
            .terms
            .active
            .and_then(|i| self.terms.tabs[i].view.clone())
        {
            v.update(cx, |v, cx| {
                v.type_text(text);
                cx.notify()
            });
        }
    }

    /// Types into a session, as the user would there: an agent's answer.
    fn type_into(
        &mut self,
        session: &str,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_terminal(session, window, cx);
        if let Some(v) = self
            .terms
            .active
            .and_then(|i| self.terms.tabs[i].view.clone())
        {
            v.update(cx, |v, cx| {
                v.type_text(text);
                cx.notify()
            });
        }
    }

    /// Takes a tab away and leaves its session as it is: the tab moves to
    /// the editor area, or its session is ended apart from it.
    fn take_terminal_tab(&mut self, i: usize, cx: &mut Context<Self>) {
        if i >= self.terms.tabs.len() {
            return;
        }
        self.terms.tabs.remove(i);
        self.terms.active = match self.terms.active {
            Some(a) if a == i => {
                (!self.terms.tabs.is_empty()).then(|| i.min(self.terms.tabs.len() - 1))
            }
            Some(a) if a > i => Some(a - 1),
            a => a,
        };
        self.remember_terminals(cx);
        cx.notify();
    }

    /// Closes a tab and ends its session, and what runs in it, as the web
    /// UI's terminals do; a session a coding agent works in is ended once
    /// the user says so. The tab shown after it takes the keyboard.
    fn close_terminal_tab(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.terms.tabs.get(i) else {
            return;
        };
        if !self.agent_in(i, cx) {
            self.end_terminal_tabs(vec![i], window, cx);
            return;
        }
        let label = tab.label(cx);
        let (session, view) = (tab.id(cx), tab.view.as_ref().map(|v| v.entity_id()));
        let me = cx.entity().downgrade();
        crate::treeops::confirm(
            &format!("End {label}?"),
            "A coding agent is working in this session. Ending the session stops the agent.",
            "End Session",
            window,
            cx,
            move |window, cx| {
                let _ = me.update(cx, |t, cx| {
                    // The tab, found again: others may have closed since.
                    let at = t.terms.tabs.iter().position(|x| {
                        x.id(cx) == session && x.view.as_ref().map(|v| v.entity_id()) == view
                    });
                    if let Some(at) = at {
                        t.end_terminal_tabs(vec![at], window, cx);
                    }
                });
            },
        );
    }

    /// Closes every tab but one and ends their sessions, once asked if a
    /// coding agent works in any of them.
    fn close_other_terminal_tabs(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(keep) = self.terms.tabs.get(i).map(|t| t.id(cx)) else {
            return;
        };
        let others: Vec<usize> = (0..self.terms.tabs.len()).filter(|&j| j != i).collect();
        let agents = others.iter().filter(|&&j| self.agent_in(j, cx)).count();
        if agents == 0 {
            self.end_terminal_tabs(others, window, cx);
            return;
        }
        let n = others.len();
        let me = cx.entity().downgrade();
        crate::treeops::confirm(
            &format!("End {n} other session{}?", if n == 1 { "" } else { "s" }),
            &format!(
                "A coding agent is working in {agents} of them. Ending the sessions stops the agents."
            ),
            "End Sessions",
            window,
            cx,
            move |window, cx| {
                let _ = me.update(cx, |t, cx| {
                    let others = (0..t.terms.tabs.len())
                        .filter(|&j| t.terms.tabs[j].id(cx) != keep)
                        .collect();
                    t.end_terminal_tabs(others, window, cx);
                });
            },
        );
    }

    /// Takes tabs away and ends their sessions; if the tab shown goes, the
    /// one shown after it takes the keyboard.
    fn end_terminal_tabs(
        &mut self,
        mut at: Vec<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        at.sort_unstable();
        at.dedup();
        let shown = self.terms.active.is_some_and(|a| at.contains(&a));
        for &i in at.iter().rev() {
            let session = self.terms.tabs.get(i).and_then(|t| t.id(cx));
            self.take_terminal_tab(i, cx);
            if let Some(session) = session {
                self.end_session(session, cx);
            }
        }
        if shown && let Some(a) = self.terms.active {
            self.select_terminal(a, true, window, cx);
        }
    }

    /// Ends a session, and what runs in it, in the environment.
    fn end_session(&self, session: String, cx: &mut Context<Self>) {
        let Some(client) = self.client(cx) else {
            return;
        };
        let env = self.env.clone();
        cx.background_spawn(async move { client.close_terminal(&env, &session) })
            .detach();
    }

    /// Moves a session from the Terminal window into the editor area, as
    /// IntelliJ's Move to Editor does: a tab of its own beside the files.
    fn terminal_to_editor(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.select_terminal(i, false, window, cx);
        let Some(view) = self.terms.tabs.get(i).and_then(|t| t.view.clone()) else {
            return;
        };
        self.take_terminal_tab(i, cx);
        self.files.push(Tab::Term(view.clone()));
        self.show_file(self.files.len() - 1, window, cx);
        window.focus(&view.focus_handle(cx), cx);
    }

    /// Moves a session from the editor area back to the Terminal window,
    /// shown there.
    fn terminal_to_window(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Tab::Term(view)) = self.files.get(i).cloned() else {
            return;
        };
        self.remove_file(i, cx);
        self.open
            .insert(Layout::slot(Tool::Terminal, cx), Tool::Terminal);
        self.terms.listed = true;
        self.terms.tabs.push(TermTab {
            session: view.read(cx).session().map(str::to_string),
            title: view.read(cx).title().to_string(),
            view: Some(view),
            rang: false,
        });
        let at = self.terms.tabs.len() - 1;
        self.remember_terminals(cx);
        self.select_terminal(at, true, window, cx);
    }

    /// The tab in the editor area holding the terminal with the keyboard.
    fn focused_editor_terminal(&self, window: &Window, cx: &App) -> Option<usize> {
        self.files.iter().position(|f| match f {
            Tab::Term(t) => t.focus_handle(cx).contains_focused(window, cx),
            _ => false,
        })
    }

    /// Closes the tab shown, as Close Tab in its terminal does, ending its
    /// session.
    fn close_shown_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(i) = self.terms.active {
            self.close_terminal_tab(i, window, cx);
        }
    }

    /// Opens the menu of sessions not open here, or closes it.
    fn toggle_terminal_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.terms.menu.take().is_some() {
            cx.notify();
            return;
        }
        let Some(client) = self.client(cx) else {
            return;
        };
        let env = self.env.clone();
        let task = cx.background_spawn(async move { client.terminals(&env) });
        cx.spawn_in(window, async move |this, cx| {
            let list = task.await.unwrap_or_default();
            let _ = this.update(cx, |t, cx| {
                let open: Vec<Option<String>> = t.terms.tabs.iter().map(|x| x.id(cx)).collect();
                t.terms.menu = Some(
                    list.into_iter()
                        .filter(|s| !open.contains(&Some(s.id.clone())))
                        .collect(),
                );
                cx.notify();
            });
        })
        .detach();
    }

    fn edit_task(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let text = text.to_string();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("What is this environment for?")
                .default_value(text)
        });
        cx.subscribe_in(&input, window, |this, _, e: &InputEvent, _, cx| {
            if let InputEvent::PressEnter { .. } = e {
                this.save_task(cx);
            }
        })
        .detach();
        input.update(cx, |i, cx| i.focus(window, cx));
        self.task_edit = Some(input);
        cx.notify();
    }

    fn save_task(&mut self, cx: &mut Context<Self>) {
        let Some(input) = self.task_edit.take() else {
            return;
        };
        let text = input.read(cx).value().to_string();
        let (place, env) = (self.place.clone(), self.env.clone());
        self.places
            .update(cx, |p, cx| p.set_task(&place, &env, &text, cx));
        cx.notify();
    }
}

impl Focusable for EnvTab {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for EnvTab {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::renderstats::count(crate::renderstats::ENV_TAB);
        for ask in std::mem::take(&mut self.pending_asks) {
            match ask {
                crate::lsppanel::Ask::Run(command) => {
                    self.new_session(None, Some(command), window, cx)
                }
                crate::lsppanel::Ask::Open(path) => self.open_file("/", &path, window, cx),
            }
        }
        for (kind, text) in std::mem::take(&mut self.pending_messages) {
            window.defer(cx, move |window, cx| {
                use gpui_component::WindowExt;
                use gpui_component::notification::Notification;
                let n = match kind {
                    1 => Notification::error(text),
                    2 => Notification::warning(text),
                    _ => Notification::info(text),
                };
                window.push_notification(n, cx);
            });
        }
        for edit in std::mem::take(&mut self.pending_edits) {
            let tab = cx.entity().downgrade();
            window.defer(cx, move |window, cx| {
                let _ = tab.update(cx, |t, cx| {
                    t.apply_edits(crate::lspops::by_file(edit), window, cx)
                });
            });
        }
        let p = palette::of(cx);
        if self.places.read(cx).get(&self.place).is_none() {
            return div()
                .p_4()
                .child("This place has been removed.")
                .into_any_element();
        }
        let Some((_, env)) = self.shown(cx) else {
            return div()
                .p_4()
                .text_color(p.muted)
                .child("This environment has been deleted or cannot be reached.")
                .into_any_element();
        };

        let stripes = Layout::stripes(cx);
        self.settle(&stripes);
        if !cx.has_active_drag() {
            self.dragging = false;
            self.dragging_tab = false;
        }
        let left = self.open.get(&Slot::Left).copied();
        let left_below = self.open.get(&Slot::LeftBelow).copied();
        let right = self.open.get(&Slot::Right).copied();
        let right_below = self.open.get(&Slot::RightBelow).copied();
        let bottom = self.open.get(&Slot::Bottom).copied();
        let shown = self.active_file().map(|d| d.read(cx).asked().to_string());
        if let Some(view) = self.problems.clone() {
            let shown = shown.clone();
            view.update(cx, |v, cx| v.set_current(shown, cx));
        }
        if let Some(chip) = self.server_chip.clone() {
            chip.update(cx, |c, cx| c.set_file(shown, cx));
        }
        if env.phase == "running" {
            if self.project.is_none() && self.is_open(Tool::Project) {
                let ws = self.workspace(&env, cx);
                let view = cx.new(|cx| ProjectView::new(ws, cx));
                self.follow_tree(&view, window, cx);
                self.subs.push(
                    cx.subscribe_in(&view, window, |t, _, e: &OpenFile, window, cx| {
                        t.open_file(&e.root, &e.path, window, cx)
                    }),
                );
                self.subs.push(cx.subscribe_in(
                    &view,
                    window,
                    |t, _, e: &crate::project::FindIn, window, cx| {
                        t.find_in(e.scope.clone(), e.replace, window, cx)
                    },
                ));
                self.subs.push(cx.subscribe_in(
                    &view,
                    window,
                    |t, _, _: &crate::project::Leave, window, cx| t.focus_editor(window, cx),
                ));
                self.subs.push(cx.subscribe(
                    &view,
                    |t, _, e: &crate::project::ShowInFilesystem, cx| {
                        t.reveal_in_filesystem(&e.0, cx)
                    },
                ));
                self.project = Some(view);
            }
            if self.structure.is_none()
                && self.is_open(Tool::Structure)
                && let Some(langs) = self.languages.clone()
            {
                self.structure = Some(cx.new(|_| crate::structure::StructureView::new(langs)));
            }
            if let Some(s) = self.structure.clone() {
                let doc = self.active_file();
                s.update(cx, |s, cx| s.follow(doc, cx));
            }
            if self.filesystem.is_none() && self.is_open(Tool::Filesystem) {
                let ws = self.workspace(&env, cx);
                let view = cx.new(|cx| ProjectView::machine(ws, cx));
                self.follow_tree(&view, window, cx);
                self.subs.push(
                    cx.subscribe_in(&view, window, |t, _, e: &OpenFile, window, cx| {
                        t.open_file(&e.root, &e.path, window, cx)
                    }),
                );
                self.subs.push(cx.subscribe_in(
                    &view,
                    window,
                    |t, _, _: &crate::project::Leave, window, cx| t.focus_editor(window, cx),
                ));
                self.filesystem = Some(view);
            }
            if let (Some(abs), Some(fs)) = (self.pending_reveal_fs.clone(), self.filesystem.clone())
            {
                self.pending_reveal_fs = None;
                fs.update(cx, |v, cx| v.reveal(&abs, cx));
            }
            if let Some(abs) = self.pending_reveal.take() {
                let shown = [self.project.clone(), self.filesystem.clone()]
                    .into_iter()
                    .flatten()
                    .any(|v| v.update(cx, |v, cx| v.reveal(&abs, cx)));
                if !shown && self.project.is_none() && self.filesystem.is_none() {
                    self.pending_reveal = Some(abs);
                }
            }
            if self.commit.is_none() && self.is_open(Tool::Commit) {
                let ws = self.workspace(&env, cx);
                let view = cx.new(|cx| CommitView::new(ws, window, cx));
                self.subs.push(
                    cx.subscribe_in(&view, window, |t, _, e: &OpenFile, window, cx| {
                        t.open_file(&e.root, &e.path, window, cx)
                    }),
                );
                self.subs.push(cx.subscribe_in(
                    &view,
                    window,
                    |t, _, e: &crate::project::Reveal, _, cx| t.reveal_in_project(&e.abs, cx),
                ));
                self.subs.push(
                    cx.subscribe_in(&view, window, |t, _, e: &ShowDiff, window, cx| {
                        t.open_diff(e.0.clone(), window, cx)
                    }),
                );
                self.commit = Some(view);
            }
            if std::mem::take(&mut self.pending_desktop) {
                self.open_desktop(window, cx);
            }
            if let (Some(view), Some(c)) = (self.commit.clone(), self.pending_compare.take()) {
                view.update(cx, |v, cx| v.compare(c.root, c.repo, c.base, cx));
            }
            if self.focus_commit
                && let Some(view) = &self.commit
            {
                self.focus_commit = false;
                let message = view.read(cx).message().focus_handle(cx);
                window.focus(&message, cx);
            }
            if self.find.is_none() && self.is_open(Tool::Find) {
                let ws = self.workspace(&env, cx);
                let view = cx.new(|cx| FindView::new(ws, window, cx));
                self.subs.push(
                    cx.subscribe_in(&view, window, |t, _, e: &OpenAt, window, cx| {
                        t.open_file_at(&e.root, &e.path, e.line, e.column, window, cx)
                    }),
                );
                window.focus(&view.focus_handle(cx), cx);
                self.find = Some(view);
            }
            if let (Some(view), Some((title, found))) =
                (self.find.clone(), self.pending_usages.take())
            {
                view.update(cx, |v, cx| v.show_usages(title, found, cx));
            }
            if let (Some(view), Some(s)) = (self.find.clone(), self.pending_find.take()) {
                view.update(cx, |v, cx| v.show(s, window, cx));
            }
            if self.problems.is_none() && self.is_open(Tool::Problems) {
                let ws = self.workspace(&env, cx);
                if let Some(langs) = self.languages.clone() {
                    let view = cx.new(|cx| ProblemsView::new(ws, langs, cx));
                    self.subs.push(cx.subscribe_in(
                        &view,
                        window,
                        |t, _, e: &OpenAt, window, cx| {
                            t.open_file_at(&e.root, &e.path, e.line, e.column, window, cx)
                        },
                    ));
                    self.subs.push(cx.subscribe_in(
                        &view,
                        window,
                        |t, _, e: &crate::problems::QuickFix, window, cx| {
                            let e = &e.0;
                            t.open_file(&e.root, &e.path, window, cx);
                            if let Some(f) = t.active_file() {
                                f.update(cx, |f, cx| f.fix_at(e.line, e.column, window, cx));
                            }
                        },
                    ));
                    self.problems = Some(view);
                }
            }
            if self.docker.is_none() && self.is_open(Tool::Docker) {
                let ws = self.workspace(&env, cx);
                let view = cx.new(|cx| DockerView::new(ws, cx));
                self.subs.push(
                    cx.subscribe_in(&view, window, |t, _, e: &OpenFile, window, cx| {
                        t.open_file(&e.root, &e.path, window, cx)
                    }),
                );
                self.subs.push(cx.subscribe_in(
                    &view,
                    window,
                    |t, _, e: &RunInTerminal, window, cx| {
                        t.new_session(None, Some(e.0.clone()), window, cx)
                    },
                ));
                self.subs.push(cx.subscribe_in(
                    &view,
                    window,
                    |t, _, e: &crate::docker::OpenLog, window, cx| {
                        t.open_log(e.id.clone(), e.name.clone(), window, cx)
                    },
                ));
                self.subs.push(
                    cx.subscribe(&view, |t, _, e: &crate::docker::OpenPort, cx| {
                        if let Some(url) = t.ports.as_ref().and_then(|v| v.read(cx).url(e.0, cx)) {
                            cx.open_url(&url);
                        }
                    }),
                );
                self.subs.push(cx.observe(&view, |_, _, cx| cx.notify()));
                self.docker = Some(view);
            }
            // Read whether its window is open or not: the toolbar's chips
            // are its ports.
            if self.ports.is_none() {
                let ws = self.workspace(&env, cx);
                let (places, place, id) =
                    (self.places.clone(), self.place.clone(), self.env.clone());
                let view = cx.new(|cx| PortsView::new(ws, places, &place, &id, cx));
                self.subs.push(cx.observe(&view, |_, _, cx| cx.notify()));
                self.ports = Some(view);
            }
            if self.git.is_none() && self.is_open(Tool::Git) {
                let ws = self.workspace(&env, cx);
                let view = cx.new(|cx| GitView::new(ws, cx));
                self.subs.push(
                    cx.subscribe_in(&view, window, |t, _, e: &ShowDiff, window, cx| {
                        t.open_diff(e.0.clone(), window, cx)
                    }),
                );
                self.git = Some(view);
            }
            if let (Some(view), Some(h)) = (self.git.clone(), self.pending_history.take()) {
                view.update(cx, |v, cx| v.show_history(&h.root, &h.path, cx));
            }
            if let (Some(view), Some(hash)) = (self.git.clone(), self.pending_commit.take()) {
                view.update(cx, |v, cx| v.select(hash, cx));
            }
        }
        // The worker keeps the logs whatever the environment is doing.
        let logs_open = self.is_open(Tool::Log);
        if self.logs.is_none()
            && logs_open
            && let Some(client) = self.client(cx)
        {
            let env = self.env.clone();
            self.logs = Some(cx.new(|cx| LogsView::new(client, &env, cx)));
        }
        if let Some(v) = &self.logs
            && v.read(cx).paused() == logs_open
        {
            v.update(cx, |v, cx| v.set_paused(!logs_open, cx));
        }
        // Performance reads while it is shown and the environment runs.
        let perf_open = self.is_open(Tool::Performance) && env.phase == "running";
        if self.performance.is_none()
            && perf_open
            && let Some(client) = self.client(cx)
        {
            let id = self.env.clone();
            let view = cx.new(|cx| crate::perf::PerformanceView::new(client, &id, cx));
            self.subs.push(cx.observe(&view, |_, _, cx| cx.notify()));
            self.performance = Some(view);
        }
        if let Some(v) = &self.performance {
            v.update(cx, |v, cx| v.set_paused(!perf_open, cx));
        }
        let sizes = Layout::sizes(cx);

        let find_popup = self.find_popup.clone();
        v_flex()
            .size_full()
            .relative()
            .key_context("EnvTab")
            .on_action(cx.listener(|t, _: &HideAllToolWindows, _, cx| t.hide_all(cx)))
            .on_action(cx.listener(|t, _: &HideActiveToolWindow, _, cx| t.hide_active(cx)))
            .on_drag_move(cx.listener(|_, e: &DragMoveEvent<Edge>, _, cx| {
                let edge = *e.drag(cx);
                let inset = match edge {
                    Edge::Left | Edge::Right => 38.,
                    Edge::Bottom => 24.,
                    Edge::Sidebar | Edge::LeftSplit | Edge::RightSplit => return,
                };
                let size = Sizes::dragged(edge, e.event.position, e.bounds, inset);
                Layout::update(cx, |s| s.set(edge, size));
            }))
            .track_focus(&self.focus)
            .on_action(cx.listener(|t, _: &ToggleProject, _, cx| t.toggle(Tool::Project, cx)))
            .on_action(cx.listener(|t, _: &ToggleCommit, _, cx| t.toggle(Tool::Commit, cx)))
            .on_action(cx.listener(|t, _: &ToggleStructure, _, cx| t.toggle(Tool::Structure, cx)))
            .on_action(cx.listener(|t, _: &ToggleTerminal, _, cx| t.toggle(Tool::Terminal, cx)))
            .on_action(cx.listener(|t, _: &ToggleProblems, _, cx| t.toggle(Tool::Problems, cx)))
            .on_action(cx.listener(|t, _: &ToggleGit, _, cx| t.toggle(Tool::Git, cx)))
            .on_action(cx.listener(|t, _: &ToggleDocker, _, cx| t.toggle(Tool::Docker, cx)))
            .on_action(cx.listener(|t, _: &FindInFiles, window, cx| t.find_in_files(window, cx)))
            .on_action(cx.listener(|t, _: &GoToLine, window, cx| t.go_to_line(window, cx)))
            .on_action(
                cx.listener(|t, _: &FindUsages, window, cx| t.find_usages(false, window, cx)),
            )
            .on_action(cx.listener(|t, _: &ShowUsages, window, cx| t.find_usages(true, window, cx)))
            .on_action(
                cx.listener(|t, _: &NextOccurrence, window, cx| t.occurrence(true, window, cx)),
            )
            .on_action(
                cx.listener(|t, _: &PreviousOccurrence, window, cx| {
                    t.occurrence(false, window, cx)
                }),
            )
            .on_action(cx.listener(|t, _: &RenameSymbol, window, cx| t.rename_symbol(window, cx)))
            .on_action(cx.listener(|t, _: &GoToImplementation, window, cx| {
                t.go_to_places("textDocument/implementation", "Implementations", window, cx)
            }))
            .on_action(cx.listener(|t, _: &GoToTypeDeclaration, window, cx| {
                t.go_to_places(
                    "textDocument/typeDefinition",
                    "Type declarations",
                    window,
                    cx,
                )
            }))
            .on_action(cx.listener(|t, _: &CloseTab, window, cx| {
                if let Some(i) = t.file {
                    t.close_file_asked(i, window, cx);
                }
            }))
            .on_action(
                cx.listener(|t, _: &ReopenClosedTab, window, cx| t.reopen_closed(window, cx)),
            )
            .on_action(
                cx.listener(|t, _: &ReplaceInFiles, window, cx| t.replace_in_files(window, cx)),
            )
            .on_action(
                cx.listener(|t, _: &crate::docedit::Reformat, window, cx| t.reformat(window, cx)),
            )
            .child(
                div()
                    .w_full()
                    .h(TOOLBAR_HEIGHT)
                    .flex_none()
                    .child(self.cached_part(Part::Toolbar, cx)),
            )
            .children(self.banners(&env, &p, cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_stretch()
                    .child(
                        div()
                            .w(STRIPE_WIDTH)
                            .flex_none()
                            .child(self.cached_part(Part::Stripe(true), cx)),
                    )
                    .child(
                        // As IntelliJ: the side windows end above the bottom
                        // one, which takes the width between the stripes.
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                h_flex()
                                    .flex_1()
                                    // Room for a few lines of the editor
                                    // however tall the bottom window is.
                                    .min_h(px(120.))
                                    .items_stretch()
                                    .when(left.is_some() || left_below.is_some(), |d| {
                                        d.child(
                                            div()
                                                .w(sizes.get(Edge::Left))
                                                .flex_none()
                                                .child(self.cached_part(Part::Side(true), cx)),
                                        )
                                    })
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .child(self.cached_part(Part::Editors, cx)),
                                    )
                                    .when(right.is_some() || right_below.is_some(), |d| {
                                        d.child(
                                            div()
                                                .w(sizes.get(Edge::Right))
                                                .flex_none()
                                                .child(self.cached_part(Part::Side(false), cx)),
                                        )
                                    }),
                            )
                            .when_some(bottom, |d, t| {
                                d.child(self.bottom(
                                    t,
                                    sizes.get(Edge::Bottom),
                                    &env,
                                    &p,
                                    window,
                                    cx,
                                ))
                            }),
                    )
                    .when(!stripes.side_empty(false) || self.dragging, |d| {
                        d.child(
                            div()
                                .w(STRIPE_WIDTH)
                                .flex_none()
                                .child(self.cached_part(Part::Stripe(false), cx)),
                        )
                    }),
            )
            .child(
                div()
                    .w_full()
                    .h(STATUS_BAR_HEIGHT)
                    .flex_none()
                    .child(self.cached_part(Part::StatusBar, cx)),
            )
            .when_some(find_popup, |d, popup| {
                d.child(
                    div()
                        .id("find-scrim")
                        .absolute()
                        .inset_0()
                        .bg(gpui::black().opacity(0.18))
                        // Nothing behind Find reacts to the pointer.
                        .occlude()
                        .on_click(cx.listener(|t, _, window, cx| t.close_find(window, cx))),
                )
                .child(
                    h_flex()
                        .absolute()
                        .top(px(36.))
                        .left_0()
                        .right_0()
                        .justify_center()
                        .child(popup),
                )
            })
            .into_any_element()
    }
}

impl EnvTab {
    /// What needs deciding about the environment, as IntelliJ's editor
    /// notifications: a strip each under the toolbar, its actions on the
    /// right, put away with × where it may be.
    fn banners(
        &self,
        env: &Environment,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        use crate::banners::{Tone, banners};
        let mut out = vec![];
        for (i, b) in banners(env).into_iter().enumerate() {
            if self.dismissed.contains(&b.key) {
                continue;
            }
            let (bg, line) = match b.tone {
                Tone::Warn => (p.busy.opacity(0.12), p.busy.opacity(0.35)),
                Tone::Info => (p.accent.opacity(0.08), p.border),
            };
            let shown = self.banner_files.as_deref() == Some(b.key.as_str());
            let mut row = h_flex()
                .id(SharedString::from(format!("env-banner-{i}")))
                .debug_selector(move || format!("env-banner-{i}"))
                .gap(px(12.))
                .px(px(12.))
                .py(px(5.))
                .bg(bg)
                .border_b_1()
                .border_color(line)
                .text_size(px(12.))
                .child(div().flex_1().min_w_0().child(b.text.clone()));
            if !b.files.is_empty() {
                let key = b.key.clone();
                row = row.child(
                    div()
                        .id(SharedString::from(format!("env-banner-files-{i}")))
                        .text_color(p.accent)
                        .cursor_pointer()
                        .hover(|s| s.underline())
                        .child(if shown { "Hide Files" } else { "Files…" })
                        .on_click(cx.listener(move |t, _, _, cx| {
                            t.banner_files = if t.banner_files.as_deref() == Some(key.as_str()) {
                                None
                            } else {
                                Some(key.clone())
                            };
                            cx.notify();
                        })),
                );
            }
            for (j, a) in b.acts.iter().enumerate() {
                let does = a.does;
                let link = div()
                    .id(SharedString::from(format!("env-banner-{i}-act-{j}")))
                    .debug_selector(move || format!("env-banner-{i}-act-{j}"))
                    .child(a.label)
                    .when(!a.ready, |d| d.text_color(p.muted))
                    .when_some(a.why.filter(|_| !a.ready), |d, why| {
                        d.tooltip(move |window, cx| {
                            gpui_component::tooltip::Tooltip::new(why).build(window, cx)
                        })
                    });
                row = row.child(if a.ready {
                    link.text_color(p.accent)
                        .cursor_pointer()
                        .hover(|s| s.underline())
                        .on_click(
                            cx.listener(move |t, _, window, cx| t.banner_act(does, window, cx)),
                        )
                } else {
                    link
                });
            }
            if b.dismissible {
                let key = b.key.clone();
                row = row.child(
                    div()
                        .id(SharedString::from(format!("env-banner-close-{i}")))
                        .text_color(p.muted)
                        .cursor_pointer()
                        .hover(|s| s.text_color(p.text))
                        .child("×")
                        .on_click(cx.listener(move |t, _, _, cx| {
                            t.dismissed.insert(key.clone());
                            cx.notify();
                        })),
                );
            }
            out.push(row.into_any_element());
            if shown {
                out.push(
                    div()
                        .px(px(24.))
                        .py(px(4.))
                        .bg(bg)
                        .border_b_1()
                        .border_color(line)
                        .text_size(px(11.))
                        .font_family(crate::diff::mono())
                        .text_color(p.muted)
                        .children(b.files.iter().map(|f| div().child(f.clone())))
                        .into_any_element(),
                );
            }
        }
        out
    }

    /// Does what a banner's action says: its image changed at once, or
    /// reset to its template once asked.
    fn banner_act(
        &mut self,
        does: crate::banners::Does,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::banners::Does;
        let (places, place, id) = (self.places.clone(), self.place.clone(), self.env.clone());
        match does {
            Does::Image { change, force } => {
                places.update(cx, |p, cx| p.change_image(&place, &id, change, force, cx))
            }
            Does::Reset => {
                let name = self
                    .places
                    .read(cx)
                    .get(&place)
                    .and_then(|(_, s)| s.environment(&id).map(|e| e.name.clone()))
                    .unwrap_or_default();
                crate::treeops::confirm(
                    &format!("Reset {name} to its template?"),
                    "Applies the template's current settings. Disks and their data are kept.",
                    "Reset",
                    window,
                    cx,
                    move |_, cx| {
                        places.update(cx, |p, cx| p.act(&place, &id, model::Action::Reset, cx))
                    },
                );
            }
        }
    }

    /// The environment's ⋯ menu, as the design's toolbar has it: its
    /// settings, stopping it, its SSH command, resetting it to its
    /// template, the web UI's page, and deleting it; what cannot be taken
    /// back is asked first.
    fn env_menu(&self, env: &Environment, cx: &mut Context<Self>) -> impl IntoElement {
        let (place, id, name) = (self.place.clone(), self.env.clone(), env.name.clone());
        let ssh = self
            .places
            .read(cx)
            .get(&self.place)
            .and_then(|(_, s)| s.me.as_ref())
            .and_then(|me| model::ssh_command(me, env));
        let stoppable = !matches!(env.phase.as_str(), "stopped" | "failed" | "deleting")
            && env.desired != "stopped";
        let stopped = matches!(env.phase.as_str(), "stopped" | "failed");
        let places = self.places.clone();
        let desktop = env.phase == "running" && env.display.as_deref() == Some("desktop");
        let me = cx.entity().downgrade();
        let focus = self.focus.clone();
        gpui_component::button::Button::new("env-more")
            .ghost()
            .small()
            .icon(gpui_component::Icon::empty().path(assets::icon("more")))
            .tooltip("More")
            .dropdown_menu_with_anchor(gpui::Anchor::TopRight, move |menu, _, cx| {
                crate::ui::modal(cx);
                let act = |action: model::Action| {
                    let (places, place, id) = (places.clone(), place.clone(), id.clone());
                    move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                        places.update(cx, |pl, cx| pl.act(&place, &id, action, cx));
                    }
                };
                let ask = |title: String, body: &'static str, ok: &'static str, action| {
                    let act = act(action);
                    move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
                        let act = act.clone();
                        crate::treeops::confirm(&title, body, ok, window, cx, move |window, cx| {
                            act(&gpui::ClickEvent::default(), window, cx)
                        });
                    }
                };
                let copy_ssh = ssh.clone();
                let me = me.clone();
                menu.action_context(focus.clone())
                    .menu("Settings…", Box::new(crate::shell::EnvironmentSettings))
                    .separator()
                    .item(
                    PopupMenuItem::new("Open Desktop")
                        .disabled(!desktop)
                        .on_click(move |_, _, cx| {
                            let _ = me.update(cx, |t, cx| {
                                t.pending_desktop = true;
                                cx.notify();
                            });
                        }),
                )
                .separator()
                .item(
                    PopupMenuItem::new("Stop")
                        .disabled(!stoppable)
                        .on_click(act(model::Action::Stop)),
                )
                .item(
                    PopupMenuItem::new("Copy SSH Command")
                        .disabled(ssh.is_none())
                        .on_click(move |_, window, cx| {
                            if let Some(c) = &copy_ssh {
                                crate::treeops::copy(c.clone(), cx);
                                use gpui_component::WindowExt;
                                window.push_notification(
                                    gpui_component::notification::Notification::info(format!(
                                        "Copied: {c}"
                                    )),
                                    cx,
                                );
                            }
                        }),
                )
                .item(
                    PopupMenuItem::new("Reset to Template…")
                        .disabled(!stopped)
                        .on_click(ask(
                            format!("Reset {name} to its template?"),
                            "Applies the template's current settings. Disks and their data are kept.",
                            "Reset",
                            model::Action::Reset,
                        )),
                )
                .item({
                    let (places, place) = (places.clone(), place.clone());
                    let path = format!("/environments/{id}");
                    PopupMenuItem::new("Open in Browser")
                        .on_click(move |_, _, cx| Places::open_web(&places, &place, &path, cx))
                })
                .separator()
                .item(PopupMenuItem::new("Delete…").on_click(ask(
                    format!("Delete {name}?"),
                    "Its disks and all data on them will be deleted. This cannot be undone.",
                    "Delete",
                    model::Action::Delete,
                )))
            })
    }

    fn toolbar(
        &self,
        config: &PlaceConfig,
        env: &Environment,
        card: &Card,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let pill = |p: &Palette| {
            h_flex()
                .gap(px(5.))
                .px(px(8.))
                .py(px(1.))
                .rounded(px(10.))
                .border_1()
                .border_color(p.border)
                .text_size(px(10.5))
                .text_color(p.muted)
        };
        let where_ = match env.phase.as_str() {
            "running" => format!("Running on {}", config.name),
            "suspended" => format!("Suspended on {}", config.name),
            "stopped" => format!("Stopped on {}", config.name),
            "failed" => format!("Failed on {}", config.name),
            phase => format!("{} on {}", capital(phase), config.name),
        };
        let phase_tone = match env.phase.as_str() {
            "running" => Tone::Good,
            "suspended" => Tone::Ring,
            "stopped" => Tone::Idle,
            "failed" => Tone::Bad,
            _ => Tone::Busy,
        };
        let (place, id) = (self.place.clone(), self.env.clone());
        let task_text = env
            .task
            .as_ref()
            .map(|t| t.text.clone())
            .unwrap_or_default();
        let lifecycle = match env.phase.as_str() {
            "running" => Some(("Suspend", model::Action::Suspend)),
            "suspended" => Some(("Resume", model::Action::Resume)),
            "stopped" | "failed" => Some(("Start", model::Action::Start)),
            _ => None,
        };

        let title =
            match &self.task_edit {
                Some(input) => h_flex()
                    .gap(px(6.))
                    .w(px(420.))
                    .child(div().flex_1().child(Input::new(input)))
                    .child(
                        primary("task-save", "Save", p)
                            .on_click(cx.listener(|t, _, _, cx| t.save_task(cx))),
                    )
                    .child(button("task-cancel", "Cancel", p).on_click(cx.listener(
                        |t, _, _, cx| {
                            t.task_edit = None;
                            cx.notify();
                        },
                    )))
                    .when(env.task.is_some(), |d| {
                        let (place, id) = (place.clone(), id.clone());
                        d.child(button("task-done", "Mark Done", p).on_click(cx.listener(
                            move |t, _, _, cx| {
                                t.task_edit = None;
                                t.places
                                    .update(cx, |pl, cx| pl.set_task(&place, &id, "", cx));
                            },
                        )))
                    }),
                None => h_flex()
                    .gap(px(6.))
                    .min_w_0()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(14.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(card.title.clone()),
                    )
                    .when(card.agent_task, |d| d.child(spark(p)))
                    .when(card.title != card.name, |d| {
                        d.child(
                            div()
                                .text_size(px(11.5))
                                .text_color(p.muted)
                                .child(card.name.clone()),
                        )
                    })
                    .child(
                        div()
                            .id("task-edit")
                            .text_color(p.muted)
                            .cursor_pointer()
                            .child("✎")
                            .on_click(cx.listener(move |t, _, window, cx| {
                                t.edit_task(&task_text, window, cx)
                            })),
                    ),
            };

        h_flex()
            .size_full()
            .gap(px(10.))
            .px(px(12.))
            .py(px(8.))
            .bg(p.surface)
            .border_b_1()
            .border_color(p.border)
            .child(title)
            .child(pill(p).child(dot(phase_tone, p)).child(where_))
            .when(env.phase == "running", |d| {
                d.when_some(self.branches.clone(), |d, b| d.child(b))
            })
            .when(env.phase == "running", |d| {
                d.children(self.port_chips(p, cx))
            })
            .when(
                env.phase == "running" && env.display.as_deref() == Some("desktop"),
                |d| {
                    let hover = p.surface_2;
                    d.child(
                        h_flex()
                            .id("open-desktop")
                            .debug_selector(|| "open-desktop".into())
                            .gap(px(4.))
                            .px(px(8.))
                            .py(px(1.))
                            .rounded(px(10.))
                            .border_1()
                            .border_color(p.border)
                            .text_size(px(11.))
                            .text_color(p.muted)
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover))
                            .child(
                                svg()
                                    .path(assets::icon("monitor"))
                                    .size(px(12.))
                                    .text_color(p.muted),
                            )
                            .child("Desktop")
                            .on_click(cx.listener(|t, _, window, cx| t.open_desktop(window, cx))),
                    )
                },
            )
            .child(div().flex_1())
            .when_some(lifecycle, |d, (label, action)| {
                let (place, id) = (place.clone(), id.clone());
                d.child(
                    button("lifecycle", label, p).on_click(cx.listener(move |t, _, _, cx| {
                        t.places
                            .update(cx, |pl, cx| pl.act(&place, &id, action, cx));
                    })),
                )
            })
            .child(self.env_menu(env, cx))
    }

    /// The ports the environment's network reaches, as the toolbar's
    /// chips: each opens in the browser.
    fn port_chips(&self, p: &Palette, cx: &mut Context<Self>) -> Vec<gpui::AnyElement> {
        let Some(view) = &self.ports else {
            return vec![];
        };
        let view = view.read(cx);
        let Some(ports) = view.ports() else {
            return vec![];
        };
        crate::ports::chips(ports)
            .into_iter()
            .map(|port| {
                let url = view.url(port, cx);
                let hover = p.surface_2;
                h_flex()
                    .id(SharedString::from(format!("port-chip-{port}")))
                    .debug_selector(move || format!("port-chip-{port}"))
                    .px(px(8.))
                    .py(px(1.))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(p.border)
                    .text_size(px(10.5))
                    .text_color(p.muted)
                    .child(format!(":{port} ↗"))
                    .when_some(url, |d, url| {
                        let tip = url.clone();
                        d.cursor_pointer()
                            .hover(move |s| s.bg(hover))
                            .tooltip(move |window, cx| {
                                gpui_component::tooltip::Tooltip::new(format!(
                                    "Open {} in the browser",
                                    tip.trim_end_matches('/')
                                ))
                                .build(window, cx)
                            })
                            .on_click(move |_, _, cx| cx.open_url(&url))
                    })
                    .into_any_element()
            })
            .collect()
    }

    fn stripe(
        &self,
        stripes: &Stripes,
        left: bool,
        (waiting, errors): (usize, usize),
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let [top, mid, foot] = Group::of_side(left);
        let accent = p.accent;
        let tab = cx.entity().downgrade();
        // An icon: clicked, its window opens or closes; dragged, it moves,
        // landing before the icon it is let go on, which shows a line above
        // it meanwhile.
        let icon = |t: Tool, group: Group, cx: &mut Context<Self>| {
            let on = self.is_open(t);
            // Agents waiting on the person, or errors the servers report.
            let badge = match t {
                Tool::Agents if waiting > 0 => Some((waiting.to_string(), p.accent)),
                Tool::Problems if errors > 0 => Some((errors.min(99).to_string(), p.bad)),
                _ => None,
            };
            let hover = p.surface_2;
            let tab = tab.clone();
            div()
                .id(SharedString::from(format!("stripe-drop-{}", t.name())))
                .pt(px(2.))
                .border_t_2()
                .border_color(gpui::transparent_black())
                .drag_over::<DraggedTool>(move |s, _, _, _| s.border_color(accent))
                .on_drop(cx.listener(move |this, d: &DraggedTool, _, cx| {
                    this.move_tool(d.0, group, Some(t), cx)
                }))
                .child(
                    div()
                        .id(SharedString::from(format!("stripe-{}", t.name())))
                        .debug_selector(move || format!("stripe-{}", t.name()))
                        .relative()
                        .size(px(28.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(6.))
                        .cursor_pointer()
                        .when(on, |d| d.bg(p.accent_soft))
                        .when(!on, move |d| d.hover(move |s| s.bg(hover)))
                        .child(
                            svg()
                                .path(assets::icon(t.icon()))
                                .size(px(16.))
                                .text_color(if on { p.accent } else { p.muted }),
                        )
                        .when_some(badge, |d, (b, bg)| {
                            d.child(
                                div()
                                    .absolute()
                                    .right(px(-3.))
                                    .top(px(-3.))
                                    .px(px(4.))
                                    .rounded(px(7.))
                                    .bg(bg)
                                    .text_color(p.on_accent)
                                    .text_size(px(9.))
                                    .line_height(px(14.))
                                    .child(b),
                            )
                        })
                        .tooltip(move |window, cx| {
                            let label = match shortcut(t) {
                                Some(k) => format!("{} {k}", t.name()),
                                None => t.name().to_string(),
                            };
                            gpui_component::tooltip::Tooltip::new(label).build(window, cx)
                        })
                        .on_drag(DraggedTool(t), move |d, _, _, cx| {
                            let _ = tab.update(cx, |this, cx| {
                                this.dragging = true;
                                cx.notify();
                            });
                            cx.new(|_| d.clone())
                        })
                        .on_click(cx.listener(move |this, _, _, cx| this.toggle(t, cx))),
                )
        };
        // The space after a group's icons: an icon let go there goes to the
        // group's end.
        let tail = |group: Group, grow: bool, cx: &mut Context<Self>| {
            div()
                .id(SharedString::from(format!("stripe-end-{group:?}")))
                .debug_selector(move || format!("stripe-end-{group:?}"))
                .w(px(28.))
                .when(grow, |d| d.flex_1().min_h(px(10.)))
                .when(!grow, |d| d.h(px(10.)).flex_none())
                .border_t_2()
                .border_color(gpui::transparent_black())
                .drag_over::<DraggedTool>(move |s, _, _, _| s.border_color(accent))
                .on_drop(cx.listener(move |this, d: &DraggedTool, _, cx| {
                    this.move_tool(d.0, group, None, cx)
                }))
        };
        let mut s = v_flex()
            .w(STRIPE_WIDTH)
            .h_full()
            .flex_none()
            .items_center()
            .py(px(4.))
            .bg(p.sidebar)
            .border_color(p.border)
            .when(left, |d| d.border_r_1())
            .when(!left, |d| d.border_l_1());
        for t in stripes.group(top) {
            s = s.child(icon(*t, top, cx));
        }
        s = s
            .child(tail(top, false, cx))
            .child(div().w(px(20.)).h(px(1.)).flex_none().bg(p.border_strong));
        for t in stripes.group(mid) {
            s = s.child(icon(*t, mid, cx));
        }
        s = s.child(tail(mid, true, cx));
        for t in stripes.group(foot) {
            s = s.child(icon(*t, foot, cx));
        }
        s.child(tail(foot, false, cx))
    }

    /// A side's tool windows: the one docked there, and the one below the
    /// line under it, split by a handle when both are open.
    #[allow(clippy::too_many_arguments)]
    fn side(
        &self,
        left: bool,
        top: Option<Tool>,
        below: Option<Tool>,
        env: &Environment,
        card: &Card,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let sizes = Layout::sizes(cx);
        let (edge, split, edge_id, split_id) = if left {
            (Edge::Left, Edge::LeftSplit, "left-edge", "left-split")
        } else {
            (Edge::Right, Edge::RightSplit, "right-edge", "right-split")
        };
        let both = top.is_some() && below.is_some();
        v_flex()
            .relative()
            .w(sizes.get(edge))
            .flex_none()
            .h_full()
            .bg(p.surface)
            .on_drag_move(cx.listener(move |_, e: &DragMoveEvent<Edge>, _, cx| {
                if *e.drag(cx) == split {
                    let f = Sizes::dragged(split, e.event.position, e.bounds, 0.);
                    Layout::update(cx, |s| s.set(split, f));
                }
            }))
            .child(layout::handle(edge_id, edge))
            .when_some(top, |d, t| {
                d.child(
                    div()
                        .relative()
                        .w_full()
                        .min_h_0()
                        .overflow_hidden()
                        .when(both, |d| d.h(relative(sizes.fraction(split))).flex_none())
                        .when(!both, |d| d.flex_1())
                        .child(self.tool_window(t, env, card, p, cx))
                        .when(both, |d| d.child(layout::handle(split_id, split))),
                )
            })
            .when_some(below, |d, t| {
                d.child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .overflow_hidden()
                        .when(top.is_some(), |d| d.border_t_1().border_color(p.border))
                        .child(self.tool_window(t, env, card, p, cx)),
                )
            })
    }

    /// A small icon button in a tool window's head, with its tip.
    fn head_button(
        &self,
        id: &str,
        icon: &'static str,
        tip: &'static str,
        p: &Palette,
        _: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let hover = p.surface_2;
        div()
            .id(SharedString::from(id.to_string()))
            .debug_selector({
                let id = id.to_string();
                move || id
            })
            .size(px(20.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .cursor_pointer()
            .hover(move |d| d.bg(hover))
            .child(
                svg()
                    .path(assets::icon(icon))
                    .size(px(14.))
                    .text_color(p.muted),
            )
            .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(tip).build(window, cx))
    }

    fn tool_window(
        &self,
        t: Tool,
        env: &Environment,
        card: &Card,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let trees = matches!(t, Tool::Project | Tool::Filesystem);
        let settings = crate::settings::Settings::get(cx);
        let (always, hidden, ignored) = (
            settings.select_opened,
            settings.show_hidden,
            settings.show_ignored,
        );
        let hover = p.surface_2;
        let head = h_flex()
            .h(px(20.))
            .flex_none()
            .gap(px(8.))
            .mb(px(8.))
            .font_weight(FontWeight::SEMIBOLD)
            .child(t.name())
            .when_some(self.summary(t, cx), |d, about| {
                d.child(
                    div()
                        .font_weight(FontWeight::NORMAL)
                        .text_color(p.muted)
                        .child(about),
                )
            })
            .child(div().flex_1())
            .when(t == Tool::Project, |d| {
                d.child(
                    self.head_button(
                        "add-folder",
                        "folder-plus",
                        "Add Folder to Workspace…",
                        p,
                        cx,
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        if let Some(ws) = this.workspace.clone() {
                            crate::addfolder::open(ws, window, cx);
                        }
                    })),
                )
            })
            .when(trees, |d| {
                d.child(
                    self.head_button(
                        &format!("collapse-all-{}", t.name()),
                        "list-collapse",
                        "Collapse All",
                        p,
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let view = match t {
                            Tool::Filesystem => this.filesystem.clone(),
                            _ => this.project.clone(),
                        };
                        if let Some(v) = view {
                            v.update(cx, |v, cx| v.collapse_all(cx));
                        }
                    })),
                )
            })
            .when(trees, |d| {
                d.child(
                    div()
                        .id(SharedString::from(format!("select-opened-{}", t.name())))
                        .size(px(20.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.))
                        .cursor_pointer()
                        .hover(move |d| d.bg(hover))
                        .child(
                            svg()
                                .path(assets::icon("locate"))
                                .size(px(14.))
                                .text_color(p.muted),
                        )
                        .tooltip(|window, cx| {
                            gpui_component::tooltip::Tooltip::new("Select Opened File")
                                .build(window, cx)
                        })
                        .on_click(cx.listener(|this, _, _, cx| this.select_opened(true, cx))),
                )
                .child(
                    gpui_component::button::Button::new(SharedString::from(format!(
                        "options-{}",
                        t.name()
                    )))
                    .ghost()
                    .xsmall()
                    .icon(gpui_component::Icon::empty().path(assets::icon("more")))
                    .dropdown_menu_with_anchor(
                        gpui::Anchor::TopRight,
                        move |menu, _, cx| {
                            crate::ui::modal(cx);
                            menu.item(
                                PopupMenuItem::new("Always Select Opened File")
                                    .checked(always)
                                    .on_click(|_, _, cx| {
                                        crate::settings::Settings::update(cx, |s| {
                                            s.select_opened = !s.select_opened
                                        })
                                    }),
                            )
                            .separator()
                            .item(
                                PopupMenuItem::new("Show Hidden Files")
                                    .checked(hidden)
                                    .on_click(|_, _, cx| {
                                        crate::settings::Settings::update(cx, |s| {
                                            s.show_hidden = !s.show_hidden
                                        })
                                    }),
                            )
                            .item(
                                PopupMenuItem::new("Show Ignored Files")
                                    .checked(ignored)
                                    .on_click(|_, _, cx| {
                                        crate::settings::Settings::update(cx, |s| {
                                            s.show_ignored = !s.show_ignored
                                        })
                                    }),
                            )
                        },
                    ),
                )
            })
            .child(
                div()
                    .id(SharedString::from(format!("hide-{}", t.name())))
                    .text_color(p.muted)
                    .font_weight(FontWeight::NORMAL)
                    .cursor_pointer()
                    .child("–")
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle(t, cx))),
            );
        let body = match t {
            Tool::Agents => self.agents(env, card, p, cx).into_any_element(),
            Tool::Project | Tool::Filesystem | Tool::Commit | Tool::Structure
                if env.phase != "running" =>
            {
                div()
                    .text_size(px(11.5))
                    .text_color(p.muted)
                    .child("The environment is not running.")
                    .into_any_element()
            }
            Tool::Filesystem if self.filesystem.is_some() => self
                .filesystem
                .clone()
                .map(|v| cached(v, cx))
                .unwrap_or_else(|| div().into_any_element()),
            Tool::Project if self.project.is_some() => self
                .project
                .clone()
                .map(|v| cached(v, cx))
                .unwrap_or_else(|| div().into_any_element()),
            Tool::Commit if self.commit.is_some() => self
                .commit
                .clone()
                .map(|v| v.into_any_element())
                .unwrap_or_else(|| div().into_any_element()),
            Tool::Structure if self.structure.is_some() => self
                .structure
                .clone()
                .map(|v| v.into_any_element())
                .unwrap_or_else(|| div().into_any_element()),
            t if t.needs_running() && env.phase != "running" => div()
                .text_size(px(11.5))
                .text_color(p.muted)
                .child("The environment is not running.")
                .into_any_element(),
            t if self.panel_view(t).is_some() => self
                .panel_view(t)
                .unwrap_or_else(|| div().into_any_element()),
            t => div()
                .text_size(px(11.5))
                .text_color(p.muted)
                .child(t.waiting())
                .into_any_element(),
        };
        v_flex()
            .size_full()
            .p(px(8.))
            .min_h_0()
            .text_size(px(12.))
            .child(head)
            .child(v_flex().flex_1().min_h_0().child(body))
    }

    fn agents(
        &self,
        env: &Environment,
        card: &Card,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let now = chrono::Utc::now();
        let mut list = v_flex().gap(px(4.));
        let mut sessions: Vec<&AgentSession> =
            env.agents.iter().filter(|a| a.state != "ended").collect();
        sessions.sort_by_key(|a| !a.needs_you);
        if sessions.is_empty() {
            return list.child(
                div()
                    .text_size(px(11.5))
                    .text_color(p.muted)
                    .child("No coding agents are running. Agents started in a terminal, such as Claude Code, appear here."),
            );
        }
        for a in sessions {
            let asking = a.state == "asking";
            let lead = card.session.as_deref() == Some(a.id.as_str());
            let state_tone = agent_tone(a);
            list = list.child(
                v_flex()
                    .gap(px(4.))
                    .px(px(6.))
                    .py(px(7.))
                    .rounded(px(6.))
                    .text_size(px(11.5))
                    .when(lead && !asking, |d| d.bg(p.accent_soft))
                    .when(asking, |d| {
                        d.bg(p.warn_bg).border_1().border_color(p.warn_border)
                    })
                    .when(!lead && !asking, |d| {
                        d.border_b_1().border_color(p.border).rounded_none()
                    })
                    .child(
                        h_flex()
                            .gap(px(6.))
                            .child(dot(state_tone, p))
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(a.agent.clone()),
                            )
                            .child(
                                div()
                                    .ml_auto()
                                    .text_size(px(10.5))
                                    .text_color(p.muted)
                                    .child(format!("{} · {}", a.state, model::age(a.since, now))),
                            ),
                    )
                    .when_some(env.task.as_ref(), |d, t| {
                        d.child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(t.text.clone()),
                        )
                    })
                    .when(asking, |d| {
                        d.when_some(a.step.clone(), |d, s| {
                            d.child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(format!("{s}?")),
                            )
                        })
                        .when_some(a.message.clone(), |d, m| {
                            d.child(div().text_color(p.muted).child(m))
                        })
                        .when(
                            a.terminal.is_some()
                                && a.message
                                    .as_deref()
                                    .is_some_and(|m| m.contains("permission")),
                            |d| {
                                let mut b = h_flex().flex_wrap().gap(px(4.));
                                for (n, (label, key)) in
                                    [("Yes", "1"), ("Yes, and don't ask again", "2"), ("No", "3")]
                                        .into_iter()
                                        .enumerate()
                                {
                                    let agent = a.id.clone();
                                    let id = SharedString::from(format!("answer-{}-{n}", a.id));
                                    let btn = if n == 0 {
                                        primary(id, label, p)
                                    } else {
                                        button(id, label, p)
                                    };
                                    b = b.child(
                                        btn.py(px(1.)).px(px(8.)).text_size(px(11.)).on_click(
                                            cx.listener(move |t, _, window, cx| {
                                                t.answer(&agent, key, window, cx)
                                            }),
                                        ),
                                    );
                                }
                                d.child(b)
                            },
                        )
                        .when(a.terminal.is_none(), |d| {
                            d.child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(p.muted)
                                    .child("Respond in the session where the agent runs."),
                            )
                        })
                    })
                    .when_some(a.terminal.clone(), |d, session| {
                        d.child(
                            h_flex().child(
                                button(
                                    SharedString::from(format!("open-{}", a.id)),
                                    "Open Session",
                                    p,
                                )
                                .py(px(1.))
                                .px(px(8.))
                                .text_size(px(11.))
                                .on_click(cx.listener(
                                    move |t, _, window, cx| t.open_terminal(&session, window, cx),
                                )),
                            ),
                        )
                    })
                    .when(!asking, |d| {
                        d.when_some(a.step.clone(), |d, s| {
                            d.child(div().text_color(p.muted).child(s))
                        })
                    }),
            );
        }
        list
    }

    /// The editor area: one group of tabs, or two side by side, the one in
    /// use taking what is opened.
    fn editors(&mut self, p: &Palette, cx: &mut Context<Self>) -> gpui::AnyElement {
        if self.other.is_none() {
            return self.group_view(true, false, p, cx);
        }
        let right = self.using_right();
        let used = self.group_view(true, right, p, cx);
        let other = self.group_view(false, !right, p, cx);
        let (l, r) = if right { (other, used) } else { (used, other) };
        let down = self.split_down;
        let pane =
            |side: &'static str, body: gpui::AnyElement, right: bool, cx: &mut Context<Self>| {
                v_flex()
                    .id(side)
                    .debug_selector(move || side.to_string())
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .when(down, |d| d.w_full())
                    .when(!down, |d| d.h_full())
                    // A click anywhere in a group makes it the one in use.
                    .capture_any_mouse_down(cx.listener(move |t, _, _, cx| t.use_side(right, cx)))
                    .child(body)
            };
        let first = pane("editors-left", l, false, cx);
        let second = pane("editors-right", r, true, cx);
        // Split Down: the second group under the first.
        if down {
            return v_flex()
                .flex_1()
                .min_h_0()
                .size_full()
                .child(first)
                .child(div().h(px(1.)).w_full().flex_none().bg(p.border))
                .child(second)
                .into_any_element();
        }
        h_flex()
            .flex_1()
            .min_h_0()
            .size_full()
            .child(first)
            .child(div().w(px(1.)).h_full().flex_none().bg(p.border))
            .child(second)
            .into_any_element()
    }

    /// A group's row of tabs and the tab shown: the group in use, or the
    /// other; on the right or not.
    fn group_view(
        &mut self,
        used: bool,
        right: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let split = self.other.is_some();
        let (files, file, scroll) = {
            let g = if used { None } else { self.other.as_mut() };
            // The tab shown is scrolled into view whenever it, or the tabs,
            // change.
            let (files, file, scroll, in_view) = match g {
                Some(g) => (&g.files, g.file, &g.tab_scroll, &mut g.tab_in_view),
                None => (
                    &self.files,
                    self.file,
                    &self.tab_scroll,
                    &mut self.tab_in_view,
                ),
            };
            let shown = (file, files.len());
            if *in_view != shown {
                *in_view = shown;
                if let Some(i) = file {
                    scroll.scroll_to_item(i);
                }
            }
            (files.clone(), file, scroll.clone())
        };
        let Some(active) = file.and_then(|i| files.get(i)).cloned() else {
            return self.no_file(p).into_any_element();
        };
        let side = if right { "r" } else { "l" };
        let selector = if right { "right-tab" } else { "file-tab" };
        // One row of tabs, scrolled sideways by the wheel when they do not
        // fit, with a list of them all at its end.
        let mut tabs = h_flex()
            .id(SharedString::from(format!("file-tabs-{side}")))
            .flex_1()
            .min_w_0()
            .overflow_x_scroll()
            .track_scroll(&scroll);
        for (i, f) in files.iter().enumerate() {
            let on = file == Some(i);
            let path = f.path(cx);
            let name = f.title(cx);
            let pinned = self.pinned.contains(&f.entity_id());
            let hover = p.surface_2;
            // The shown tab of the group not in use is drawn quieter.
            let strong = on && (used || !split);
            let accent = p.accent;
            tabs = tabs.child(
                h_flex()
                    .id(SharedString::from(format!("file-tab-{side}{i}")))
                    .debug_selector(move || format!("{selector}-{i}"))
                    .flex_none()
                    .gap(px(6.))
                    .px(px(12.))
                    .py(px(5.))
                    .border_r_1()
                    .border_color(p.border)
                    .cursor_pointer()
                    .when(on, |d| d.bg(p.bg))
                    .when(strong, |d| d.text_color(p.text))
                    .when(!strong, |d| d.text_color(p.muted))
                    .when(!on, move |d| d.hover(move |s| s.bg(hover)))
                    // Dragged, it moves: before the tab it is let go on.
                    .on_drag(
                        DraggedTab {
                            right,
                            i,
                            title: name.clone(),
                        },
                        {
                            let tab = cx.entity().downgrade();
                            move |d, _, _, cx| {
                                let _ = tab.update(cx, |t, cx| {
                                    t.dragging_tab = true;
                                    cx.notify();
                                });
                                cx.new(|_| d.clone())
                            }
                        },
                    )
                    .drag_over::<DraggedTab>(move |s, _, _, _| s.border_l_2().border_color(accent))
                    .on_drop(cx.listener(move |t, d: &DraggedTab, window, cx| {
                        t.move_tab(d.right, d.i, right, Some(i), window, cx)
                    }))
                    .child(div().max_w(px(220.)).truncate().child(name))
                    .child(if pinned {
                        // A pinned tab shows its pin, which unpins it.
                        div()
                            .id(SharedString::from(format!("file-pin-{side}{i}")))
                            .debug_selector(move || format!("file-pin-{i}"))
                            .child(
                                svg()
                                    .path(assets::icon("pin"))
                                    .size(px(11.))
                                    .text_color(p.muted),
                            )
                            .on_click(cx.listener(move |t, _: &gpui::ClickEvent, _, cx| {
                                cx.stop_propagation();
                                t.use_side(right, cx);
                                t.pin_tab(i, false, cx);
                            }))
                            .into_any_element()
                    } else {
                        div()
                            .id(SharedString::from(format!("file-close-{side}{i}")))
                            .text_color(p.muted)
                            .child("×")
                            .on_click(cx.listener(move |t, _: &gpui::ClickEvent, window, cx| {
                                cx.stop_propagation();
                                t.use_side(right, cx);
                                t.close_file_asked(i, window, cx);
                            }))
                            .into_any_element()
                    })
                    .tooltip({
                        let path = path.clone();
                        move |window, cx| {
                            gpui_component::tooltip::Tooltip::new(path.clone()).build(window, cx)
                        }
                    })
                    .on_click(cx.listener(move |t, _, window, cx| {
                        t.use_side(right, cx);
                        t.show_file(i, window, cx)
                    }))
                    // As in IntelliJ, the middle button closes a tab.
                    .on_mouse_down(
                        gpui::MouseButton::Middle,
                        cx.listener(move |t, _, window, cx| {
                            t.use_side(right, cx);
                            t.close_file_asked(i, window, cx)
                        }),
                    )
                    .context_menu({
                        let (count, tab) = (files.len(), cx.entity().downgrade());
                        let rel = self
                            .workspace
                            .as_ref()
                            .and_then(|w| {
                                let w = w.read(cx);
                                let root =
                                    w.project_of(&path)?.root.trim_end_matches('/').to_string();
                                path.strip_prefix(&format!("{root}/")).map(str::to_string)
                            })
                            .unwrap_or_else(|| path.clone());
                        move |menu, _, cx| {
                            crate::ui::modal(cx);
                            Self::tab_menu(
                                menu,
                                TabAt {
                                    i,
                                    count,
                                    right,
                                    split,
                                    pinned,
                                },
                                path.clone(),
                                rel.clone(),
                                tab.clone(),
                            )
                        }
                    }),
            );
        }
        let overflowing = scroll.max_offset().x > px(0.);
        let all: Vec<(usize, String)> = files
            .iter()
            .enumerate()
            .map(|(i, f)| (i, f.title(cx).to_string()))
            .collect();
        let tab = cx.entity().downgrade();
        let soft = p.accent_soft;
        let bar = h_flex()
            .flex_none()
            .border_b_1()
            .border_color(p.border)
            .text_size(px(11.5))
            // Let go on the row past the tabs, a tab goes to the end.
            .on_drop(cx.listener(move |t, d: &DraggedTab, window, cx| {
                t.move_tab(d.right, d.i, right, None, window, cx)
            }))
            .child(tabs)
            .when(overflowing, |d| {
                d.child(
                    div().flex_none().px(px(4.)).child(
                        gpui_component::button::Button::new(SharedString::from(format!(
                            "file-tabs-all-{side}"
                        )))
                        .ghost()
                        .xsmall()
                        .icon(gpui_component::Icon::empty().path(assets::icon("chevron-down")))
                        .tooltip("All Open Files")
                        .dropdown_menu_with_anchor(
                            gpui::Anchor::TopRight,
                            move |mut menu, _, cx| {
                                crate::ui::modal(cx);
                                for (i, title) in &all {
                                    let (i, tab) = (*i, tab.clone());
                                    menu = menu.item(
                                        PopupMenuItem::new(title.clone())
                                            .checked(file == Some(i))
                                            .on_click(move |_, window, cx| {
                                                let _ = tab.update(cx, |t, cx| {
                                                    t.use_side(right, cx);
                                                    t.show_file(i, window, cx)
                                                });
                                            }),
                                    );
                                }
                                menu
                            },
                        ),
                    ),
                )
            });
        let dragging = self.dragging_tab;
        let body = div()
            .relative()
            .flex_1()
            .min_h_0()
            // A terminal moved here: its Close Tab is this tab's.
            .on_action(cx.listener(|t, _: &termview::CloseSession, window, cx| {
                if let Some(i) = t.focused_editor_terminal(window, cx) {
                    t.close_file_asked(i, window, cx);
                }
            }))
            .child(active.element(cx))
            // While a tab is dragged: on the other group's editor it moves
            // there; with one group, on the right half it splits right.
            .when(dragging && split && !used, |d| {
                d.child(
                    div()
                        .absolute()
                        .inset_0()
                        .drag_over::<DraggedTab>(move |s, _, _, _| s.bg(soft))
                        .on_drop(cx.listener(move |t, d: &DraggedTab, window, cx| {
                            t.move_tab(d.right, d.i, right, None, window, cx)
                        })),
                )
            })
            .when(dragging && !split, |d| {
                d.child(
                    div()
                        .id("split-zone")
                        .debug_selector(|| "split-zone".into())
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .right_0()
                        .w(gpui::relative(0.5))
                        .drag_over::<DraggedTab>(move |s, _, _, _| s.bg(soft))
                        .on_drop(cx.listener(move |t, d: &DraggedTab, window, cx| {
                            t.move_tab(d.right, d.i, true, None, window, cx)
                        })),
                )
            });
        v_flex()
            .flex_1()
            .min_h_0()
            .child(bar)
            .child(body)
            .into_any_element()
    }

    /// A starting environment in place of its editors: each step of its
    /// start, as the web's start progress shows them, the one on with what
    /// its worker says, how far through where that can be measured, and
    /// Tailscale's login link where the start waits at one; and its logs.
    fn start_view(
        &self,
        env: &Environment,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        use model::StepState;
        let steps = model::start_steps(env);
        let reason = model::start_reason(env);
        let amount = model::start_amount(env);
        let sign_in = model::start_sign_in(env).map(str::to_string);
        let on = steps.iter().any(|s| s.state == StepState::Now);
        let mut list = v_flex().gap(px(8.));
        for (i, s) in steps.iter().enumerate() {
            let circle = div()
                .size(px(20.))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .text_size(px(11.));
            let circle = match s.state {
                StepState::Done => circle.bg(p.good).child(
                    svg()
                        .path(assets::icon("check"))
                        .size(px(12.))
                        .text_color(p.on_accent),
                ),
                StepState::Now => circle
                    .bg(p.accent)
                    .text_color(p.on_accent)
                    .child((i + 1).to_string()),
                StepState::Later => circle
                    .border_1()
                    .border_color(p.border_strong)
                    .text_color(p.muted)
                    .child((i + 1).to_string()),
            };
            let now = s.state == StepState::Now;
            let mut body = v_flex().flex_1().min_w_0().gap(px(4.)).pt(px(1.)).child(
                div()
                    .text_size(px(13.))
                    .when(now, |d| d.font_weight(FontWeight::SEMIBOLD))
                    .child(s.label),
            );
            if now {
                if let Some(r) = &reason {
                    body = body.child(
                        div()
                            .text_size(px(11.5))
                            .text_color(p.muted)
                            .child(r.clone()),
                    );
                }
                if let Some((f, words)) = &amount {
                    body = body
                        .child(
                            div()
                                .mt(px(2.))
                                .h(px(5.))
                                .w_full()
                                .rounded(px(3.))
                                .overflow_hidden()
                                .bg(p.surface_2)
                                .child(div().h_full().w(gpui::relative(*f)).bg(p.accent)),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(p.muted)
                                .child(format!("{}% · {words}", (f * 100.).floor())),
                        );
                }
                if let Some(url) = sign_in.clone() {
                    body = body.child(
                        v_flex()
                            .items_start()
                            .gap(px(6.))
                            .mt(px(4.))
                            .child(
                                primary("start-sign-in", "Sign In to Tailscale", p)
                                    .debug_selector(|| "start-sign-in".into())
                                    .on_click(move |_, _, cx| cx.open_url(&url)),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(p.muted)
                                    .child("The environment joins your tailnet as your device, and takes no connection from it."),
                            ),
                    );
                }
            }
            list = list.child(
                h_flex()
                    .items_start()
                    .gap(px(8.))
                    .when(s.state == StepState::Later, |d| d.opacity(0.55))
                    .child(circle)
                    .child(body),
            );
        }
        // From the top, so a short editor area scrolls it rather than
        // cutting off its heading.
        v_flex()
            .id("start-view")
            .size_full()
            .overflow_y_scroll()
            .items_center()
            .p(px(24.))
            .child(
                v_flex()
                    .w(px(440.))
                    .max_w_full()
                    .gap(px(14.))
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(14.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(format!("Starting {}", env.name)),
                            )
                            .child(button("start-logs", "Show Logs", p).on_click(cx.listener(
                                |t, _, _, cx| {
                                    if !t.is_open(Tool::Log) {
                                        t.toggle(Tool::Log, cx);
                                    }
                                },
                            ))),
                    )
                    .when(!on, |d| {
                        d.child(
                            div().text_size(px(12.)).text_color(p.muted).child(
                                reason
                                    .clone()
                                    .unwrap_or_else(|| "Waiting for a worker".into()),
                            ),
                        )
                    })
                    .child(list),
            )
    }

    fn no_file(&self, p: &Palette) -> impl IntoElement {
        let mut keys = v_flex().gap(px(6.)).items_center();
        for t in [Tool::Project, Tool::Terminal, Tool::Commit, Tool::Git] {
            if let Some(k) = shortcut(t) {
                keys = keys.child(
                    h_flex()
                        .gap(px(10.))
                        .child(div().w(px(110.)).text_right().child(t.name()))
                        .child(div().w(px(70.)).text_color(p.accent).child(k)),
                );
            }
        }
        v_flex()
            .flex_1()
            .min_h_0()
            .items_center()
            .justify_center()
            .gap(px(14.))
            .text_color(p.muted)
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("No file open"),
            )
            .child(keys)
    }

    fn bottom(
        &mut self,
        t: Tool,
        height: gpui::Pixels,
        env: &Environment,
        p: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        if t == Tool::Terminal {
            return self
                .terminal_window(height, env, p, window, cx)
                .into_any_element();
        }
        let view = self.panel_view(t);
        let body = match view {
            Some(view) if env.phase == "running" || !t.needs_running() => {
                div().flex_1().min_h_0().child(view).into_any_element()
            }
            _ if env.phase != "running" && t.needs_running() => div()
                .px(px(10.))
                .py(px(6.))
                .text_size(px(11.))
                .text_color(p.muted)
                .child("The environment is not running.")
                .into_any_element(),
            _ => div()
                .px(px(10.))
                .py(px(6.))
                .text_size(px(11.))
                .text_color(p.muted)
                .child(t.waiting())
                .into_any_element(),
        };
        v_flex()
            .relative()
            .h(height)
            // Shorter when the window has less room than the size kept,
            // so it never runs under the status bar.
            .flex_shrink(1.)
            .min_h_0()
            .bg(p.surface)
            .child(layout::handle("bottom-edge", Edge::Bottom))
            .child(
                h_flex()
                    .gap(px(6.))
                    .px(px(10.))
                    .py(px(5.))
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text)
                    .border_b_1()
                    .border_color(p.border)
                    .child(t.name())
                    .when_some(self.summary(t, cx), |d, about| {
                        d.child(
                            div()
                                .font_weight(FontWeight::NORMAL)
                                .text_color(p.muted)
                                .child(about),
                        )
                    }),
            )
            .child(body)
            .into_any_element()
    }

    /// The view a tool window shows that is the same wherever it docks.
    fn panel_view(&self, t: Tool) -> Option<gpui::AnyElement> {
        match t {
            Tool::Git => self.git.clone().map(|v| v.into_any_element()),
            Tool::Find => self.find.clone().map(|v| v.into_any_element()),
            Tool::Problems => self.problems.clone().map(|v| v.into_any_element()),
            Tool::Docker => self.docker.clone().map(|v| v.into_any_element()),
            Tool::Log => self.logs.clone().map(|v| v.into_any_element()),
            Tool::Ports => self.ports.clone().map(|v| v.into_any_element()),
            Tool::Performance => self.performance.clone().map(|v| v.into_any_element()),
            _ => None,
        }
    }

    /// What a tool window's title says beside its name.
    fn summary(&self, t: Tool, cx: &App) -> Option<String> {
        match t {
            Tool::Docker => self.docker.as_ref()?.read(cx).summary(),
            Tool::Ports => self.ports.as_ref()?.read(cx).summary(),
            Tool::Performance => self.performance.as_ref()?.read(cx).summary(),
            _ => None,
        }
    }

    /// The Terminal tool window: a tab per session, then the one shown.
    fn terminal_window(
        &mut self,
        height: gpui::Pixels,
        env: &Environment,
        p: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let running = env.phase == "running";
        if running {
            self.list_terminals(window, cx);
        }
        // The screen's colours, a theme's where the settings choose one:
        // the tab in front is drawn as part of it.
        let (screen_fg, screen_bg) = crate::termthemes::screen_colours(cx);
        // The tab in front of the user has its bell seen.
        if window.is_window_active()
            && let Some(tab) = self.terms.active.and_then(|i| self.terms.tabs.get_mut(i))
            && tab.rang
        {
            tab.rang = false;
            cx.emit(EnvSignal::Marks);
        }
        let mut tabs = h_flex().gap(px(2.)).min_w_0().overflow_hidden();
        for (i, tab) in self.terms.tabs.iter().enumerate() {
            let on = self.terms.active == Some(i);
            let id = tab.id(cx);
            let agent = env
                .agents
                .iter()
                .find(|a| a.terminal.is_some() && a.terminal == id && a.state != "ended");
            // What its program says it is doing (OSC 7501), where no
            // agent's session says more.
            let status = agent
                .is_none()
                .then(|| tab.view.as_ref().and_then(|v| v.read(cx).status()))
                .flatten();
            let status_tone = status.as_ref().and_then(|s| {
                use crate::terminal::StatusState as S;
                match s.state {
                    S::Blocked => Some(Tone::Wait),
                    S::Error => Some(Tone::Bad),
                    S::Working => Some(Tone::Busy),
                    S::Done => Some(Tone::Good),
                    _ => None,
                }
            });
            let said = status.filter(|s| !s.message.is_empty()).map(|s| {
                let who = if s.title.is_empty() { s.app } else { s.title };
                if who.is_empty() {
                    s.message
                } else {
                    format!("{who}: {}", s.message)
                }
            });
            // Paused out of sight in Low Data Mode, the tab says so.
            let said = said.or_else(|| {
                let paused = tab
                    .view
                    .as_ref()
                    .is_some_and(|v| *v.read(cx).state() == termview::State::Paused);
                paused.then(|| "Paused: Low Data Mode".to_string())
            });
            let hover = screen_bg;
            let accent = p.accent;
            tabs = tabs.child(
                h_flex()
                    .id(("term-tab", i))
                    // Dragged, it takes the place of the tab it is let go
                    // on, the edge it goes beside marked.
                    .on_drag(
                        DraggedTerminal {
                            i,
                            title: tab.label(cx),
                        },
                        |d, _, _, cx| cx.new(|_| d.clone()),
                    )
                    .drag_over::<DraggedTerminal>(move |s, d, _, _| {
                        if d.i < i {
                            s.border_r_2().border_color(accent)
                        } else {
                            s.border_l_2().border_color(accent)
                        }
                    })
                    .on_drop(
                        cx.listener(move |t, d: &DraggedTerminal, _, cx| {
                            t.move_terminal(d.i, i, cx)
                        }),
                    )
                    .debug_selector(move || format!("term-tab-{i}"))
                    .gap(px(5.))
                    .px(px(10.))
                    .py(px(2.))
                    .rounded_t(px(5.))
                    .cursor_pointer()
                    .text_color(if on { screen_fg } else { p.idle })
                    .when(on, |d| d.bg(screen_bg))
                    .when(!on, move |d| d.hover(move |s| s.bg(hover.opacity(0.6))))
                    .when_some(agent, |d, a| d.child(dot(agent_tone(a), p).size(px(7.))))
                    .when_some(status_tone, |d, t| d.child(dot(t, p).size(px(7.))))
                    .child(div().max_w(px(160.)).truncate().child(tab.label(cx)))
                    .when(tab.rang, |d| {
                        d.child(
                            svg()
                                .path(assets::icon("bell"))
                                .size(px(11.))
                                .text_color(p.busy),
                        )
                    })
                    .when_some(said, |d, said| {
                        d.tooltip(move |window, cx| {
                            gpui_component::tooltip::Tooltip::new(said.clone()).build(window, cx)
                        })
                    })
                    .child(
                        div()
                            .id(("term-close", i))
                            .text_color(p.idle)
                            .child("×")
                            .on_click(cx.listener(move |t, _: &gpui::ClickEvent, window, cx| {
                                cx.stop_propagation();
                                t.close_terminal_tab(i, window, cx);
                            })),
                    )
                    .on_click(
                        cx.listener(move |t, _, window, cx| t.select_terminal(i, true, window, cx)),
                    )
                    // A right-click shows the tab, so it is clear what the
                    // menu is about.
                    .on_mouse_down(
                        gpui::MouseButton::Right,
                        cx.listener(move |t, _, window, cx| {
                            t.select_terminal(i, false, window, cx)
                        }),
                    )
                    .context_menu({
                        let me = cx.entity().downgrade();
                        let only = self.terms.tabs.len() == 1;
                        move |menu, _, cx| {
                            crate::ui::modal(cx);
                            terminal_tab_menu(menu, me.clone(), i, only)
                        }
                    }),
            );
        }
        let menu = self.terms.menu.clone();
        let body = match self
            .terms
            .active
            .and_then(|i| self.terms.tabs.get(i))
            .and_then(|t| t.view.clone())
        {
            Some(v) if running => cached(v, cx),
            _ => div()
                .px(px(10.))
                .py(px(6.))
                .text_size(px(11.))
                .text_color(p.idle)
                .child(if running {
                    "Starting a terminal…"
                } else {
                    "The environment is not running."
                })
                .into_any_element(),
        };
        v_flex()
            .relative()
            .h(height)
            // Shorter when the window has less room than the size kept,
            // so it never runs under the status bar.
            .flex_shrink(1.)
            .min_h_0()
            .bg(p.term_bg)
            // The session commands from a terminal's menu and keys.
            .on_action(
                cx.listener(|t, _: &termview::NewSession, window, cx| t.new_terminal(window, cx)),
            )
            .on_action(cx.listener(|t, _: &termview::CloseSession, window, cx| {
                t.close_shown_terminal(window, cx)
            }))
            .child(layout::handle("bottom-edge", Edge::Bottom))
            .child(
                h_flex()
                    .gap(px(2.))
                    .px(px(6.))
                    .pt(px(4.))
                    .text_size(px(11.))
                    .child(
                        div()
                            .pl(px(4.))
                            .pr(px(10.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.term_fg)
                            .child("Terminal"),
                    )
                    .child(tabs)
                    .when(running, |d| {
                        d.child(
                            div()
                                .id("term-new")
                                .px(px(6.))
                                .text_color(p.idle)
                                .cursor_pointer()
                                .child("+")
                                .on_click(
                                    cx.listener(|t, _, window, cx| t.new_terminal(window, cx)),
                                ),
                        )
                        .child(
                            div()
                                .id("term-more")
                                .px(px(4.))
                                .text_color(p.idle)
                                .cursor_pointer()
                                .child("▾")
                                .on_click(cx.listener(|t, _, window, cx| {
                                    t.toggle_terminal_menu(window, cx)
                                })),
                        )
                    }),
            )
            .child(div().flex_1().min_h_0().bg(screen_bg).child(body))
            .when_some(menu, |d, list| {
                let mut m = v_flex()
                    .absolute()
                    .top(px(26.))
                    .left(px(80.))
                    .min_w(px(240.))
                    .p(px(4.))
                    .rounded(px(6.))
                    .bg(p.surface)
                    .border_1()
                    .border_color(p.border)
                    .text_size(px(12.))
                    .text_color(p.text)
                    .child(
                        div()
                            .id("term-menu-new")
                            .px(px(8.))
                            .py(px(4.))
                            .rounded(px(4.))
                            .cursor_pointer()
                            .hover(|s| s.bg(p.surface_2))
                            .child("New Session")
                            .on_click(cx.listener(|t, _, window, cx| t.new_terminal(window, cx))),
                    );
                if list.is_empty() {
                    m = m.child(
                        div()
                            .px(px(8.))
                            .py(px(4.))
                            .text_color(p.muted)
                            .child("No other sessions"),
                    );
                }
                for (i, s) in list.into_iter().enumerate() {
                    let id = s.id.clone();
                    let label = if s.title.is_empty() {
                        s.id.clone()
                    } else {
                        s.title.clone()
                    };
                    m = m.child(
                        div()
                            .id(("term-menu", i))
                            .px(px(8.))
                            .py(px(4.))
                            .rounded(px(4.))
                            .cursor_pointer()
                            .hover(|s| s.bg(p.surface_2))
                            .child(label)
                            .on_click(cx.listener(move |t, _, window, cx| {
                                t.open_terminal(&id, window, cx)
                            })),
                    );
                }
                d.child(m)
            })
    }

    fn status_bar(
        &self,
        config: &PlaceConfig,
        env: &Environment,
        p: &Palette,
        cx: &App,
    ) -> impl IntoElement {
        // The file shown: where it is, from its environment's home, the
        // caret's line and column, and its language.
        let file = self.active_file().map(|f| {
            let f = f.read(cx);
            let (line, col) = f.position(cx);
            let path = f.path().to_string();
            let crumbs = path.trim_start_matches('/').replace('/', " › ");
            // Its line separators, encoding and indentation, and its
            // language server, or its language where it has none.
            let (props, indent) = f.file_props();
            let mut about: Vec<String> = vec![format!("{line}:{col}")];
            if let Some(props) = props {
                about.extend(props.separator.clone());
                if let Some(enc) = &props.encoding {
                    about.push(if props.bom {
                        format!("{enc} BOM")
                    } else {
                        enc.clone()
                    });
                }
            }
            about.extend(indent.map(|i| i.to_string()));
            // The chip says the language, where there is no server.
            if self.server_chip.is_none() {
                about.push(docedit::language(&path).to_string());
            }
            (crumbs, about)
        });
        // Whether the file shown is on disk.
        let saved = self.active_file().and_then(|f| f.read(cx).saved());
        let size = match (env.cpus, env.memory_mib) {
            (Some(c), Some(m)) => format!("{c} vCPUs · {} GB", (m as f64 / 1024.).round()),
            _ => String::new(),
        };
        h_flex()
            .w_full()
            .h(STATUS_BAR_HEIGHT)
            .flex_none()
            .gap(px(14.))
            .px(px(12.))
            .bg(p.sidebar)
            .border_t_1()
            .border_color(p.border)
            .text_size(px(11.))
            .text_color(p.muted)
            .whitespace_nowrap()
            .child(match &file {
                Some((crumbs, _)) => crumbs.clone(),
                None => format!("{} › {}", config.name, env.name),
            })
            .child(div().flex_1())
            .when_some(saved, |d, s| match s {
                docedit::Saved::Saved => d.child("Saved"),
                docedit::Saved::Saving => d.child("Saving…"),
                docedit::Saved::Failed(e) => d.child(
                    div()
                        .text_color(p.bad)
                        .max_w(px(360.))
                        .truncate()
                        .child(format!("Not saved: {e}")),
                ),
            })
            .when_some(file, |d, (_, about)| d.children(about))
            .when_some(
                self.server_chip
                    .clone()
                    .filter(|_| self.active_file().is_some()),
                |d, c| d.child(c),
            )
            .child(self.net.clone())
            .when_some(env.worker.clone(), |d, w| d.child(format!("on {w}")))
            .child(size)
            .child(div().size(px(6.)).rounded_full().bg(tone(
                if env.phase == "running" {
                    Tone::Good
                } else {
                    Tone::Idle
                },
                p,
            )))
    }
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

/// How tall the toolbar is, its line under it included, how wide a stripe
/// of tool windows' buttons is, and how tall the status bar: the parts
/// drawn as views of their own have sizes of their own.
const TOOLBAR_HEIGHT: gpui::Pixels = px(42.);
const STRIPE_WIDTH: gpui::Pixels = px(38.);
const STATUS_BAR_HEIGHT: gpui::Pixels = px(24.);

/// The parts of the tab drawn as views of their own: the toolbar, the
/// stripes and side windows (left or right), the editors and the status
/// bar. The bottom window is drawn with the tab, the terminal it holds
/// being drawn for its every output anyway.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Part {
    Toolbar,
    Stripe(bool),
    Side(bool),
    Editors,
    StatusBar,
}

/// A part of the tab, drawn from the tab's state as a view of its own and
/// embedded with `cached`: a frame another part asks for, a terminal's
/// output say, leaves it as it was drawn. The tab's every notifying draws
/// it again, and a view it holds notifying draws it with that view.
struct TabPart {
    tab: gpui::WeakEntity<EnvTab>,
    part: Part,
    _tab: gpui::Subscription,
}

impl Render for TabPart {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::renderstats::count(crate::renderstats::TAB_PARTS);
        let part = self.part;
        self.tab
            .update(cx, |t, cx| t.render_part(part, cx))
            .unwrap_or_else(|_| div().into_any_element())
    }
}

impl EnvTab {
    /// The place's settings and the environment, while both are there.
    fn shown(&self, cx: &App) -> Option<(PlaceConfig, Environment)> {
        let (config, state) = self.places.read(cx).get(&self.place)?;
        Some((config.clone(), state.environment(&self.env)?.clone()))
    }

    /// How many coding agents wait for the user, and how many errors the
    /// language servers report: the stripes mark both.
    fn counts(&self, env: &Environment, cx: &App) -> (usize, usize) {
        let waiting = env.agents.iter().filter(|a| a.needs_you).count();
        let errors = self.languages.as_ref().map_or(0, |l| {
            crate::problems::errors_in(l.read(cx).diagnostics().values())
        });
        (waiting, errors)
    }

    /// A part of the tab as its view draws it, filling what holds it.
    fn cached_part(&mut self, part: Part, cx: &mut Context<Self>) -> gpui::AnyElement {
        let view = match self.parts.get(&part) {
            Some(v) => v.clone(),
            None => {
                let tab = cx.entity();
                let view = cx.new(|cx| TabPart {
                    tab: tab.downgrade(),
                    part,
                    _tab: cx.observe(&tab, |_, _, cx| cx.notify()),
                });
                self.parts.insert(part, view.clone());
                view
            }
        };
        cached(view, cx)
    }

    fn render_part(&mut self, part: Part, cx: &mut Context<Self>) -> gpui::AnyElement {
        let p = palette::of(cx);
        let Some((config, env)) = self.shown(cx) else {
            return div().into_any_element();
        };
        let card = model::card(&config, &env, chrono::Utc::now());
        match part {
            Part::Toolbar => self
                .toolbar(&config, &env, &card, &p, cx)
                .into_any_element(),
            Part::Stripe(left) => {
                let stripes = Layout::stripes(cx);
                let counts = self.counts(&env, cx);
                self.stripe(&stripes, left, counts, &p, cx)
                    .into_any_element()
            }
            Part::Side(left) => {
                let (top, below) = if left {
                    (Slot::Left, Slot::LeftBelow)
                } else {
                    (Slot::Right, Slot::RightBelow)
                };
                let top = self.open.get(&top).copied();
                let below = self.open.get(&below).copied();
                self.side(left, top, below, &env, &card, &p, cx)
                    .into_any_element()
            }
            Part::Editors if matches!(env.phase.as_str(), "pending" | "starting") => v_flex()
                .size_full()
                .bg(p.surface)
                .child(self.start_view(&env, &p, cx))
                .into_any_element(),
            Part::Editors => v_flex()
                .size_full()
                .bg(p.surface)
                .child(self.editors(&p, cx))
                .into_any_element(),
            Part::StatusBar => self.status_bar(&config, &env, &p, cx).into_any_element(),
        }
    }
}

/// A view drawn from its last frame until it is notified or the window
/// refreshed (focus, the settings and the appearance refresh it): a frame
/// another part of the window asks for, a terminal's output say, lays it
/// out and paints it again only if it changed. It fills what holds it,
/// which must have a size of its own. A view embedded so must notify
/// whatever changes what it shows, including what the tab asks of it.
///
/// The view is read here, in every frame that embeds it, so its notifying
/// reaches the window. A window hears an entity only if its last frame
/// read it, and a frame that reuses a cached view counts only what the
/// view's last drawing read first: not the view itself when the tab made
/// it or read it earlier in that frame.
fn cached<V: Render>(v: Entity<V>, cx: &App) -> gpui::AnyElement {
    let _ = v.read(cx);
    v.cached(gpui::StyleRefinement::default().size_full())
        .into_any_element()
}

/// Where an index in a list ends up when the item at `from` moves to `to`.
pub fn moved(i: usize, from: usize, to: usize) -> usize {
    if i == from {
        to
    } else if from < i && i <= to {
        i - 1
    } else if to <= i && i < from {
        i + 1
    } else {
        i
    }
}

/// An agent session's dot.
fn agent_tone(a: &AgentSession) -> Tone {
    match a.state.as_str() {
        "asking" => Tone::Wait,
        "finished" if a.needs_you => Tone::Good,
        "working" => Tone::Busy,
        _ => Tone::Idle,
    }
}

/// A path a terminal showed, as an absolute one: from `dir` when relative,
/// from the home folder after `~/`, with `.` and `..` worked out.
pub fn terminal_path(path: &str, dir: Option<&str>, home: Option<&str>) -> Option<String> {
    let joined = if path.starts_with('/') {
        path.to_string()
    } else if let Some(rest) = path.strip_prefix("~/") {
        format!("{}/{rest}", home?)
    } else {
        format!("{}/{path}", dir?)
    };
    let mut parts: Vec<&str> = vec![];
    for part in joined.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    Some(format!("/{}", parts.join("/")))
}
