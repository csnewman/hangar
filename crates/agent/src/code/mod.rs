//! The Code tab's service in the guest, run by the agent as the
//! environment's user, on a unix socket the agent joins the browser to. One
//! runs per root folder; a tab may work in another folder, named in its
//! hello.

mod child;
mod connection;
mod docker;
mod docs;
mod error;
mod fileops;
mod files;
mod frame;
mod git;
mod goland;
mod hub;
mod lsp;
mod paths;
mod ports;
mod preview;
mod repos;
mod search;
mod settings;
mod store;
mod trust;
mod workspace;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tokio::net::UnixListener;
use tokio::signal::unix::{SignalKind, signal};

use docker::Docker;
use docs::Documents;
use files::Files;
use goland::GoLand;
use hub::Hub;
use preview::Preview;
use repos::Repos;
use search::Search;
use settings::SettingsFile;
use trust::Trust;
use workspace::WorkspaceFile;

/// What serves one folder, shared by every tab that has it open: its files,
/// its git repositories, and searches in it.
pub struct Folder {
    pub root: PathBuf,
    pub files: Arc<Files>,
    pub repos: Arc<Repos>,
    pub search: Search,
    /// Its language servers, by language.
    pub hubs: Mutex<HashMap<String, Arc<Hub>>>,
}

/// The service's own: the folder it was started on, the one serving any
/// other folder, and what every tab shares.
pub struct Services {
    pub root: PathBuf,
    pub home: PathBuf,
    folders: Mutex<HashMap<PathBuf, Arc<Folder>>>,
    /// The shared documents, which are everyone's whatever folder they
    /// opened them from.
    pub docs: Arc<Documents>,
    pub settings: SettingsFile,
    pub workspace: WorkspaceFile,
    /// Serves files over HTTP for an HTML file's preview.
    pub preview: Preview,
    pub docker: Arc<Docker>,
    /// Which folders' code may run: where language servers start.
    pub trust: Trust,
    /// Go by GoLand's builds, kept up to date while the settings choose it.
    pub goland: Arc<GoLand>,
}

impl Services {
    /// The server to start for a language in a folder: Go by GoLand for Go
    /// when the settings choose it, else as `lsp::find` finds one.
    pub fn find_server(
        &self,
        root: &Path,
        language: &str,
        settings: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<(lsp::Spec, PathBuf), serde_json::Value> {
        if language == "go"
            && let Some(found) = self.goland.find(root, settings)
        {
            return found;
        }
        lsp::find(language, settings)
    }

    pub fn folder(&self, dir: &Path) -> Arc<Folder> {
        self.folders
            .lock()
            .unwrap()
            .entry(dir.to_path_buf())
            .or_insert_with(|| {
                Arc::new(Folder {
                    root: dir.to_path_buf(),
                    files: Files::new(dir),
                    repos: Repos::new(dir),
                    search: Search::new(dir),
                    hubs: Mutex::new(HashMap::new()),
                })
            })
            .clone()
    }
}

pub async fn serve(socket: PathBuf, root: PathBuf, trust: Option<PathBuf>) -> std::io::Result<()> {
    let root = paths::resolve(&std::env::current_dir()?, &root);
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"));
    let s = Arc::new(Services {
        folders: Mutex::new(HashMap::new()),
        docs: Documents::new(&root),
        settings: SettingsFile::new(&home),
        workspace: WorkspaceFile::new(&root),
        preview: Preview::new(),
        docker: Docker::new(),
        trust: Trust::new(trust, &home),
        goland: GoLand::new(&home),
        home,
        root,
    });
    tokio::spawn(keep_goland(s.clone()));

    if socket.exists() {
        std::fs::remove_file(&socket)?;
    }
    let listener = UnixListener::bind(&socket)?;
    println!(
        "hangar-code: serving {} on {}",
        s.root.display(),
        socket.display()
    );

    let mut term = signal(SignalKind::terminate())?;
    let mut int = signal(SignalKind::interrupt())?;
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (stream, _) = accepted?;
                tokio::spawn(connection::run(stream, s.clone()));
            }
            _ = term.recv() => break,
            _ = int.recv() => break,
        }
    }
    let hubs: Vec<Arc<Hub>> = s
        .folders
        .lock()
        .unwrap()
        .values()
        .flat_map(|f| f.hubs.lock().unwrap().values().cloned().collect::<Vec<_>>())
        .collect();
    for h in hubs {
        h.kill();
    }
    s.docs.save_all().await;
    Ok(())
}

/// Keeps Go by GoLand up to date while the settings choose it: a look as
/// the service starts, as it is chosen, and every two hours; and each of
/// its servers on an older build than the one put in place started again,
/// every tab using it told so and starting it once more.
async fn keep_goland(s: Arc<Services>) {
    let mut settings = s.settings.subscribe();
    let mut builds = s.goland.builds();
    loop {
        if GoLand::chosen(&s.settings.get().await) && s.goland.due() {
            s.goland.check();
        }
        tokio::select! {
            _ = tokio::time::sleep(std::time::Duration::from_secs(60)) => {}
            r = settings.recv() => {
                if matches!(r, Err(tokio::sync::broadcast::error::RecvError::Closed)) {
                    return;
                }
            }
            r = builds.changed() => {
                if r.is_err() {
                    return;
                }
                let Some(current) = s.goland.current_dir() else { continue };
                let old: Vec<Arc<Hub>> = s
                    .folders
                    .lock()
                    .unwrap()
                    .values()
                    .flat_map(|f| f.hubs.lock().unwrap().values().cloned().collect::<Vec<_>>())
                    .filter(|h| {
                        let c = Path::new(&h.command);
                        c.starts_with(s.goland.root()) && !c.starts_with(&current)
                    })
                    .collect();
                for h in old {
                    h.stop("Go by GoLand was updated");
                }
            }
        }
    }
}
