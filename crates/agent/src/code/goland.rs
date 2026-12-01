//! Go by GoLand, JetBrains' language server for Go, which the service
//! starts for Go when the Code settings choose it (`goServer: "goland"`).
//!
//! JetBrains publishes it as an editor extension on Open VSX, whose
//! `server-bundle.json` names the server's archive on download.jetbrains.com
//! and its SHA-256. Each build stops working 30 days after it was made, and
//! newer ones come often, so while it is chosen the service looks for a
//! newer one as it starts and every two hours, downloads it into the
//! environment (`~/.local/share/hangar/goland-server`, a folder per build)
//! and has the servers it runs on an older build start again on it. The
//! services of one environment share the download, one look at a time,
//! through a lock on the folder. Before anything is fetched, JetBrains is
//! asked whether its products may be used from where the environment is,
//! as its extension asks.
//!
//! The server starts as its extension starts it for a folder (JetBrains'
//! launcher code is Apache 2.0): through the router beside it, `bin/lsp-router
//! --server-launcher bin/intellij-server -- --eula HASH`, which runs it as a
//! daemon for the folder, its indexes kept under the cache folder
//! (`~/.cache/JetBrains/IntelliJServer`) from one start to the next, and
//! ends it once idle. HASH is the first 16 hex digits of the SHA-256 of the
//! terms the person accepted, which ship with each build (`EULA.txt`); their
//! region and what they share with JetBrains go in its environment, and the
//! workspace it serves in `initializationOptions`. Until a build is in place and its terms are
//! accepted, Go's server is missing, and says which.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::sync::watch;

use super::lsp::Spec;

/// The extension's listing, and where JetBrains says whether its products
/// may be used; `HANGAR_GOLAND_FEED` and `HANGAR_GOLAND_GEO` name others.
const FEED: &str = "https://open-vsx.org/api/JetBrains/goland-server";
const GEO: &str = "https://download.jetbrains.com/check-location";

/// How often a newer build is looked for while it is chosen, and how soon
/// again after a look that failed.
const EVERY: Duration = Duration::from_secs(2 * 3600);
const RETRY: Duration = Duration::from_secs(15 * 60);

/// The extension's package, which is read for its bundle's description
/// alone, and the largest server archive taken.
const MAX_PACKAGE: u64 = 64 << 20;
const MAX_ARCHIVE: u64 = 4 << 30;

/// The extension's name, which names the workspace to its server.
const PRODUCT: &str = "goland-server";
const LAUNCHER: &str = "intellij-server";
const ROUTER: &str = "lsp-router";

/// The regions JetBrains' terms are offered for, and what may be shared
/// with it beside sharing nothing.
pub const REGIONS: [&str; 7] = [
    "africa",
    "americas",
    "apac",
    "china",
    "europe",
    "middle_east",
    "oceania",
];
const SHARING: [&str; 2] = ["full", "anonymous"];

/// What JetBrains says where its products may not be used, should it say
/// nothing itself.
const RESTRICTED: &str = "We are sorry, but we are currently unable to provide our products or services to you due to export control regulations";

/// A look under way, or how the last one ended.
#[derive(Clone, Debug, Default)]
enum Phase {
    #[default]
    Idle,
    Checking,
    Downloading {
        got: u64,
        total: u64,
    },
    Failed(String),
    Unavailable(String),
}

/// The build in place: the extension's version it came with, the
/// server's, and its folder.
#[derive(Clone, Serialize, Deserialize)]
struct Current {
    extension: String,
    server: String,
    dir: PathBuf,
}

/// Why a look ended without a build.
enum Ended {
    Unavailable(String),
    Failed(String),
}

impl From<io::Error> for Ended {
    fn from(e: io::Error) -> Self {
        Ended::Failed(e.to_string())
    }
}

pub struct GoLand {
    root: PathBuf,
    feed: String,
    geo: String,
    phase: Mutex<Phase>,
    /// Whether a look is under way in this service, and when the last ended.
    looking: Mutex<bool>,
    last: Mutex<Option<Instant>>,
    /// Counts the builds put in place, for whoever runs their servers.
    builds: watch::Sender<u64>,
}

impl GoLand {
    pub fn new(home: &Path) -> Arc<GoLand> {
        let data = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".local/share"));
        let or = |var: &str, default: &str| {
            std::env::var(var)
                .ok()
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| default.to_string())
        };
        Arc::new(GoLand {
            root: data.join("hangar").join(PRODUCT),
            feed: or("HANGAR_GOLAND_FEED", FEED),
            geo: or("HANGAR_GOLAND_GEO", GEO),
            phase: Mutex::new(Phase::Idle),
            looking: Mutex::new(false),
            last: Mutex::new(None),
            builds: watch::channel(0).0,
        })
    }

    /// Whether the settings choose it for Go.
    pub fn chosen(settings: &Map<String, Value>) -> bool {
        settings.get("goServer").and_then(Value::as_str) == Some("goland")
    }

    /// The folder its builds are in.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The folder of the build in place.
    pub fn current_dir(&self) -> Option<PathBuf> {
        self.current().map(|c| c.dir)
    }

    pub fn builds(&self) -> watch::Receiver<u64> {
        self.builds.subscribe()
    }

    fn current(&self) -> Option<Current> {
        let c: Current = serde_json::from_slice(&fs::read(self.root.join("current")).ok()?).ok()?;
        launcher(&c.dir).is_file().then_some(c)
    }

    /// Whether it is time to look for a newer build.
    pub fn due(&self) -> bool {
        let failed = matches!(*self.phase.lock().unwrap(), Phase::Failed(_));
        match *self.last.lock().unwrap() {
            None => true,
            Some(at) => at.elapsed() >= if failed { RETRY } else { EVERY },
        }
    }

    /// Where it stands, for the panels: what is under way, the build in
    /// place, and its terms while the person has yet to accept them.
    pub fn status(&self, settings: &Map<String, Value>) -> Value {
        if !Self::chosen(settings) {
            return json!({ "state": "off" });
        }
        let phase = self.phase.lock().unwrap().clone();
        let current = self.current();
        let mut s = match (&phase, &current) {
            (Phase::Unavailable(m), _) => json!({ "state": "unavailable", "message": m }),
            (Phase::Downloading { got, total }, _) => {
                json!({ "state": "downloading", "got": got, "total": total })
            }
            (Phase::Failed(m), None) => json!({ "state": "failed", "message": m }),
            (_, None) => match self.elsewhere() {
                // Another service of the environment downloads it.
                Some((got, total)) => json!({ "state": "downloading", "got": got, "total": total }),
                None => json!({ "state": "checking" }),
            },
            (_, Some(c)) => match terms(&c.dir) {
                None => json!({ "state": "failed", "message": "the build has no terms beside it" }),
                Some((text, hash)) if accepted(settings) != Some(hash.as_str()) => {
                    json!({ "state": "terms", "terms": text, "hash": hash })
                }
                Some(_) => json!({ "state": "ready" }),
            },
        };
        if let Some(c) = &current {
            s["version"] = json!(c.extension);
            s["server"] = json!(c.server);
        }
        if let (Phase::Failed(m), Some(_)) = (&phase, &current) {
            s["message"] = json!(m);
        }
        s
    }

    /// A download under way in another service: what of it has come.
    fn elsewhere(&self) -> Option<(u64, u64)> {
        let path = self.root.join("progress");
        let fresh = fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()?
            .elapsed()
            .ok()?
            < Duration::from_secs(30);
        let text = fs::read_to_string(path).ok().filter(|_| fresh)?;
        let (got, total) = text.trim().split_once(' ')?;
        Some((got.parse().ok()?, total.parse().ok()?))
    }

    /// The server to start for Go in root when the settings choose this
    /// one, or why there is none (as `lsp::find` gives it); none when they
    /// do not choose it.
    pub fn find(
        self: &Arc<Self>,
        root: &Path,
        settings: &Map<String, Value>,
    ) -> Option<Result<(Spec, PathBuf), Value>> {
        if !Self::chosen(settings) {
            return None;
        }
        let status = self.status(settings);
        let state = status["state"].as_str().unwrap_or_default();
        if state != "ready" {
            if matches!(state, "checking" | "failed") {
                self.check();
            }
            let why = match state {
                "downloading" => format!(
                    "Go by GoLand is downloading ({} of {} MB)",
                    status["got"].as_u64().unwrap_or(0) >> 20,
                    status["total"].as_u64().unwrap_or(0) >> 20
                ),
                "terms" => "accept JetBrains' terms for Go by GoLand to start it".into(),
                "unavailable" => format!(
                    "Go by GoLand is unavailable here: {}",
                    status["message"].as_str().unwrap_or_default()
                ),
                "failed" => format!(
                    "Go by GoLand could not be downloaded: {}",
                    status["message"].as_str().unwrap_or_default()
                ),
                _ => "Go by GoLand is being looked up".into(),
            };
            return Some(Err(
                json!({ "missing": why, "install": [], "goland": status }),
            ));
        }
        let c = self.current()?;
        let (_, hash) = terms(&c.dir)?;
        let own = settings.get("goland");
        let mut env = vec![];
        let jvm: Vec<String> = own
            .and_then(|g| g.get("jvmArgs"))
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(quoted).collect())
            .unwrap_or_default();
        if !jvm.is_empty() {
            env.push(("IJ_JAVA_OPTIONS".into(), jvm.join(" ")));
        }
        if let Some(d) = own
            .and_then(|g| g.get("dataSharing"))
            .and_then(Value::as_str)
            .filter(|d| SHARING.contains(d))
        {
            env.push(("INTELLIJ_DATA_SHARING".into(), d.into()));
        }
        if let Some(r) = own
            .and_then(|g| g.get("region"))
            .and_then(Value::as_str)
            .filter(|r| REGIONS.contains(r))
        {
            env.push(("INTELLIJ_REGION".into(), r.into()));
        }
        let root = root.display().to_string();
        let workspace = format!("{}#{PRODUCT}", root.trim_end_matches('/'));
        let path = launcher(&c.dir);
        let router = c.dir.join("bin").join(ROUTER);
        // A build without its router runs the server on its own, its
        // indexes in a folder of its own for each start.
        let (command, args) = if router.is_file() {
            let launcher = path.display().to_string();
            (
                router,
                vec![
                    "--server-launcher".into(),
                    launcher,
                    "--".into(),
                    "--eula".into(),
                    hash,
                ],
            )
        } else {
            (path, vec!["--stdio".into(), "--eula".into(), hash])
        };
        let spec = Spec::at(&command, args, env, json!({ "workspaceId": workspace }));
        Some(Ok((spec, command)))
    }

    /// Looks for a newer build in the background, unless a look is under
    /// way in this service.
    pub fn check(self: &Arc<Self>) {
        {
            let mut looking = self.looking.lock().unwrap();
            if *looking {
                return;
            }
            *looking = true;
        }
        let me = self.clone();
        tokio::task::spawn_blocking(move || {
            let ended = me.look();
            *me.last.lock().unwrap() = Some(Instant::now());
            *me.phase.lock().unwrap() = match ended {
                Ok(placed) => {
                    if placed {
                        me.builds.send_modify(|n| *n += 1);
                    }
                    Phase::Idle
                }
                Err(Ended::Unavailable(m)) => Phase::Unavailable(m),
                Err(Ended::Failed(e)) => {
                    eprintln!("hangar-code: looking for Go by GoLand: {e}");
                    Phase::Failed(e)
                }
            };
            *me.looking.lock().unwrap() = false;
        });
    }

    /// Puts the latest build in place unless it is there; whether it put
    /// one there. One look at a time in the environment.
    fn look(&self) -> Result<bool, Ended> {
        fs::create_dir_all(&self.root)?;
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.root.join(".lock"))?;
        // SAFETY: the descriptor is open for as long as lock lives.
        if unsafe { libc::flock(std::os::fd::AsRawFd::as_raw_fd(&lock), libc::LOCK_EX) } != 0 {
            return Err(io::Error::last_os_error().into());
        }
        let agent = http();
        if let Ok(r) = agent.get(&self.geo).call()
            && r.status().as_u16() == 451
        {
            let why = r
                .headers()
                .get("error-message")
                .and_then(|v| v.to_str().ok())
                .unwrap_or(RESTRICTED)
                .to_string();
            return Err(Ended::Unavailable(why));
        }
        let platform = platform()?;
        let latest: Value =
            serde_json::from_slice(&fetch(&agent, &format!("{}/latest", self.feed), 1 << 20)?)
                .map_err(|e| Ended::Failed(format!("the extension's listing: {e}")))?;
        let version = latest["version"]
            .as_str()
            .ok_or_else(|| Ended::Failed("the extension's listing has no version".into()))?
            .to_string();
        let previous = self.current();
        if previous.as_ref().is_some_and(|c| c.extension == version) {
            return Ok(false);
        }
        *self.phase.lock().unwrap() = Phase::Checking;
        let package = latest["downloads"][platform].as_str().ok_or_else(|| {
            Ended::Failed(format!(
                "Go by GoLand {version} has no build for {platform}"
            ))
        })?;
        let bundle: Value = serde_json::from_slice(&zip_entry(
            &fetch(&agent, package, MAX_PACKAGE)?,
            "extension/server-bundle.json",
        )?)
        .map_err(|e| Ended::Failed(format!("the extension's server bundle: {e}")))?;
        let field = |k: &str| {
            bundle[k]
                .as_str()
                .filter(|v| !v.is_empty())
                .map(str::to_string)
                .ok_or_else(|| Ended::Failed(format!("the extension's server bundle has no {k}")))
        };
        let (url, server, sha256) = (field("url")?, field("version")?, field("sha256")?);
        if !server
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        {
            return Err(Ended::Failed(format!("the server's version {server:?}")));
        }
        let dir = self.root.join(&server);
        if !launcher(&dir).is_file() {
            self.download(&agent, &url, &sha256, &server)?;
        }
        let current = Current {
            extension: version,
            server: server.clone(),
            dir: dir.clone(),
        };
        let text = serde_json::to_vec_pretty(&current).map_err(|e| Ended::Failed(e.to_string()))?;
        let tmp = self.root.join(".current");
        fs::write(&tmp, text)?;
        fs::rename(&tmp, self.root.join("current"))?;
        // The build before stays for a server still running on it.
        let keep: Vec<PathBuf> = std::iter::once(dir)
            .chain(previous.map(|p| p.dir))
            .collect();
        for e in fs::read_dir(&self.root)?.flatten() {
            let p = e.path();
            let name = e.file_name();
            if p.is_dir() && !name.to_string_lossy().starts_with('.') && !keep.contains(&p) {
                let _ = fs::remove_dir_all(&p);
            }
        }
        Ok(true)
    }

    /// Downloads the server's archive, checks it, and unpacks it into its
    /// build's folder.
    fn download(
        &self,
        agent: &ureq::Agent,
        url: &str,
        sha256: &str,
        server: &str,
    ) -> Result<(), Ended> {
        let incoming = self.root.join(".incoming");
        let _ = fs::remove_dir_all(&incoming);
        fs::create_dir_all(&incoming)?;
        let archive = incoming.join("server.archive");
        let resp = agent
            .get(url)
            .call()
            .map_err(|e| Ended::Failed(format!("{url}: {e}")))?;
        if resp.status().as_u16() != 200 {
            return Err(Ended::Failed(format!("{url}: {}", resp.status())));
        }
        let total: u64 = resp
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        if total > MAX_ARCHIVE {
            return Err(Ended::Failed(format!(
                "the server's archive is {} MB",
                total >> 20
            )));
        }
        let mut body = resp
            .into_body()
            .into_with_config()
            .limit(MAX_ARCHIVE)
            .reader();
        let mut out = fs::File::create(&archive)?;
        let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
        let mut buf = vec![0u8; 1 << 20];
        let mut got = 0u64;
        loop {
            let n = body.read(&mut buf)?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])?;
            digest.update(&buf[..n]);
            got += n as u64;
            *self.phase.lock().unwrap() = Phase::Downloading { got, total };
            let _ = fs::write(self.root.join("progress"), format!("{got} {total}"));
        }
        out.sync_all()?;
        let _ = fs::remove_file(self.root.join("progress"));
        let found = hex(digest.finish().as_ref());
        if !found.eq_ignore_ascii_case(sha256) {
            return Err(Ended::Failed(format!(
                "the server's archive is not the one published: its SHA-256 is {found}"
            )));
        }
        let unpacked = incoming.join("unpacked");
        fs::create_dir_all(&unpacked)?;
        // Linux's builds are gzipped tar archives, macOS's zip archives,
        // whatever their names say.
        let mut magic = [0u8; 4];
        fs::File::open(&archive)?.read_exact(&mut magic)?;
        match magic {
            [0x1f, 0x8b, ..] => {
                let mut tar =
                    tar::Archive::new(flate2::read::GzDecoder::new(fs::File::open(&archive)?));
                tar.set_preserve_permissions(false);
                tar.unpack(&unpacked)
                    .map_err(|e| Ended::Failed(format!("unpacking the server's archive: {e}")))?;
            }
            [b'P', b'K', 3, 4] => unzip(&archive, &unpacked)?,
            _ => {
                return Err(Ended::Failed(
                    "the server's archive is neither a gzipped tar nor a zip archive".into(),
                ));
            }
        }
        // The archive holds the server's folder, or what is in it.
        let top = if launcher(&unpacked).is_file() {
            unpacked.clone()
        } else {
            fs::read_dir(&unpacked)?
                .flatten()
                .map(|e| e.path())
                .find(|p| launcher(p).is_file())
                .ok_or_else(|| {
                    Ended::Failed(format!("the server's archive has no bin/{LAUNCHER}"))
                })?
        };
        let dir = self.root.join(server);
        let _ = fs::remove_dir_all(&dir);
        fs::rename(&top, &dir)?;
        let _ = fs::remove_dir_all(&incoming);
        Ok(())
    }
}

/// Unpacks a zip archive into dest: its folders, its files (stored or
/// deflated, with their Unix modes where it has them) and its symbolic
/// links, none of which may reach outside dest.
fn unzip(archive: &Path, dest: &Path) -> Result<(), Ended> {
    use std::io::{Seek, SeekFrom};
    let bad = |what: &str| Ended::Failed(format!("the server's archive: {what}"));
    let mut f = fs::File::open(archive)?;
    let len = f.metadata()?.len();
    let tail_len = len.min(22 + 0xffff);
    f.seek(SeekFrom::Start(len - tail_len))?;
    let mut tail = vec![0u8; tail_len as usize];
    f.read_exact(&mut tail)?;
    let end = (0..=tail.len().saturating_sub(22))
        .rev()
        .find(|&o| le(&tail, o, 4) == Some(0x0605_4b50))
        .ok_or_else(|| bad("it has no directory"))?;
    let field = |o: usize, n: usize| le(&tail, end + o, n).ok_or_else(|| bad("its directory"));
    let (mut count, mut size, mut at) = (field(10, 2)?, field(12, 4)?, field(16, 4)?);
    if count == 0xffff || size == 0xffff_ffff || at == 0xffff_ffff {
        // Zip64: its end of the directory is where the locator before says.
        let locator = end
            .checked_sub(20)
            .filter(|&o| le(&tail, o, 4) == Some(0x0706_4b50))
            .ok_or_else(|| bad("its zip64 directory"))?;
        let z = le(&tail, locator + 8, 8).ok_or_else(|| bad("its zip64 directory"))?;
        let mut rec = [0u8; 56];
        f.seek(SeekFrom::Start(z))?;
        f.read_exact(&mut rec)?;
        if le(&rec, 0, 4) != Some(0x0606_4b50) {
            return Err(bad("its zip64 directory"));
        }
        let get = |o: usize| le(&rec, o, 8).ok_or_else(|| bad("its zip64 directory"));
        (count, size, at) = (get(32)?, get(40)?, get(48)?);
    }
    if size > 64 << 20 {
        return Err(bad("its directory is too large"));
    }
    let mut dir = vec![0u8; size as usize];
    f.seek(SeekFrom::Start(at))?;
    f.read_exact(&mut dir)?;
    let mut o = 0usize;
    for _ in 0..count {
        let get = |at: usize, n: usize| le(&dir, o + at, n).ok_or_else(|| bad("its directory"));
        if get(0, 4)? != 0x0201_4b50 {
            return Err(bad("its directory"));
        }
        let (method, made_by) = (get(10, 2)?, get(4, 2)? >> 8);
        let (mut csize, mut usize_, mut local) = (get(20, 4)?, get(24, 4)?, get(42, 4)?);
        let (name_len, extra_len, comment_len) = (
            get(28, 2)? as usize,
            get(30, 2)? as usize,
            get(32, 2)? as usize,
        );
        let mode = if made_by == 3 {
            (get(38, 4)? >> 16) as u32
        } else {
            0
        };
        let name = dir
            .get(o + 46..o + 46 + name_len)
            .and_then(|b| std::str::from_utf8(b).ok())
            .ok_or_else(|| bad("a name"))?
            .to_string();
        // Zip64's sizes and offset, for those too large for their fields.
        let extra = dir
            .get(o + 46 + name_len..o + 46 + name_len + extra_len)
            .unwrap_or(&[]);
        let mut e = 0;
        while e + 4 <= extra.len() {
            let (id, n) = (
                le(extra, e, 2).unwrap_or(0),
                le(extra, e + 2, 2).unwrap_or(0) as usize,
            );
            if id == 1 {
                let mut x = e + 4;
                for v in [&mut usize_, &mut csize, &mut local] {
                    if *v == 0xffff_ffff {
                        *v = le(extra, x, 8).ok_or_else(|| bad("a zip64 field"))?;
                        x += 8;
                    }
                }
            }
            e += 4 + n;
        }
        o += 46 + name_len + extra_len + comment_len;
        let rel = Path::new(name.trim_end_matches('/'));
        if rel.is_absolute()
            || rel
                .components()
                .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            return Err(bad(&format!("{name:?} is outside it")));
        }
        let path = dest.join(rel);
        if name.ends_with('/') || mode & 0o170000 == 0o040000 {
            fs::create_dir_all(&path)?;
            continue;
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut head = [0u8; 30];
        f.seek(SeekFrom::Start(local))?;
        f.read_exact(&mut head)?;
        if le(&head, 0, 4) != Some(0x0403_4b50) {
            return Err(bad(&name));
        }
        let skip = 30 + le(&head, 26, 2).unwrap_or(0) + le(&head, 28, 2).unwrap_or(0);
        f.seek(SeekFrom::Start(local + skip))?;
        let data = (&mut f).take(csize);
        let mut content: Box<dyn Read + '_> = match method {
            0 => Box::new(data),
            8 => Box::new(flate2::read::DeflateDecoder::new(data)),
            m => return Err(bad(&format!("{name} is compressed by method {m}"))),
        };
        if mode & 0o170000 == 0o120000 {
            let mut target = String::new();
            content.take(4096).read_to_string(&mut target)?;
            // A link may reach no further up than the archive's top.
            let mut depth = rel.components().count() as i64 - 1;
            for c in Path::new(&target).components() {
                depth += match c {
                    std::path::Component::Normal(_) => 1,
                    std::path::Component::CurDir => 0,
                    std::path::Component::ParentDir => -1,
                    _ => -1_000,
                };
                if depth < 0 {
                    return Err(bad(&format!("{name} links outside it")));
                }
            }
            let _ = fs::remove_file(&path);
            std::os::unix::fs::symlink(&target, &path)?;
            continue;
        }
        let mut out = fs::File::create(&path)?;
        let wrote = io::copy(&mut content, &mut out)?;
        if wrote != usize_ {
            return Err(bad(&format!("{name} is not as long as it says")));
        }
        let perm = if mode & 0o777 != 0 {
            mode & 0o777
        } else {
            0o644
        };
        fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(perm))?;
    }
    Ok(())
}

/// A little-endian number of n bytes at o.
fn le(b: &[u8], o: usize, n: usize) -> Option<u64> {
    let s = b.get(o..o + n)?;
    Some(s.iter().rev().fold(0u64, |v, &x| (v << 8) | u64::from(x)))
}

fn launcher(dir: &Path) -> PathBuf {
    dir.join("bin").join(LAUNCHER)
}

/// A build's terms, and the hash of them its server is told of their
/// acceptance with.
fn terms(dir: &Path) -> Option<(String, String)> {
    let text = fs::read_to_string(dir.join("EULA.txt")).ok()?;
    let d = ring::digest::digest(&ring::digest::SHA256, text.as_bytes());
    Some((text, hex(d.as_ref())[..16].to_string()))
}

/// The hash of the terms the settings say the person accepted.
fn accepted(settings: &Map<String, Value>) -> Option<&str> {
    settings.get("goland")?.get("eula")?.as_str()
}

/// The extension's name for this machine's builds.
fn platform() -> Result<&'static str, Ended> {
    Ok(match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => "linux-x64",
        ("linux", "aarch64") => "linux-arm64",
        ("macos", "aarch64") => "darwin-arm64",
        ("macos", "x86_64") => "darwin-x64",
        (os, arch) => {
            return Err(Ended::Failed(format!(
                "there is no build for {os} on {arch}"
            )));
        }
    })
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(30)))
        .timeout_recv_response(Some(Duration::from_secs(60)))
        .user_agent(concat!("hangar-agent/", env!("CARGO_PKG_VERSION")))
        .build()
        .new_agent()
}

/// What a URL answers, if it answers 200, up to max bytes.
fn fetch(agent: &ureq::Agent, url: &str, max: u64) -> Result<Vec<u8>, Ended> {
    let resp = agent
        .get(url)
        .call()
        .map_err(|e| Ended::Failed(format!("{url}: {e}")))?;
    if resp.status().as_u16() != 200 {
        return Err(Ended::Failed(format!("{url}: {}", resp.status())));
    }
    let mut out = vec![];
    resp.into_body()
        .into_with_config()
        .limit(max)
        .reader()
        .read_to_end(&mut out)?;
    Ok(out)
}

/// One file of a zip archive, stored or deflated.
fn zip_entry(zip: &[u8], name: &str) -> Result<Vec<u8>, Ended> {
    let bad = |what: &str| Ended::Failed(format!("the extension's package: {what}"));
    let u16_at = |o: usize| {
        zip.get(o..o + 2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]) as usize)
    };
    let u32_at = |o: usize| {
        zip.get(o..o + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
    };
    // The end of the central directory is in the last 64 KiB and more.
    let from = zip.len().saturating_sub(22 + 0xffff);
    let end = (from..zip.len().saturating_sub(21))
        .rev()
        .find(|&o| u32_at(o) == Some(0x0605_4b50))
        .ok_or_else(|| bad("not a zip archive"))?;
    let count = u16_at(end + 10).ok_or_else(|| bad("its directory"))?;
    let mut at = u32_at(end + 16).ok_or_else(|| bad("its directory"))?;
    for _ in 0..count {
        if u32_at(at) != Some(0x0201_4b50) {
            return Err(bad("its directory"));
        }
        let method = u16_at(at + 10).ok_or_else(|| bad("its directory"))?;
        let size = u32_at(at + 20).ok_or_else(|| bad("its directory"))?;
        let name_len = u16_at(at + 28).ok_or_else(|| bad("its directory"))?;
        let extra = u16_at(at + 30).ok_or_else(|| bad("its directory"))?;
        let comment = u16_at(at + 32).ok_or_else(|| bad("its directory"))?;
        let local = u32_at(at + 42).ok_or_else(|| bad("its directory"))?;
        let here = zip
            .get(at + 46..at + 46 + name_len)
            .ok_or_else(|| bad("its directory"))?;
        if here == name.as_bytes() {
            if u32_at(local) != Some(0x0403_4b50) {
                return Err(bad(name));
            }
            let skip = 30
                + u16_at(local + 26).ok_or_else(|| bad(name))?
                + u16_at(local + 28).ok_or_else(|| bad(name))?;
            let data = zip
                .get(local + skip..local + skip + size)
                .ok_or_else(|| bad(name))?;
            return match method {
                0 => Ok(data.to_vec()),
                8 => {
                    let mut out = vec![];
                    flate2::read::DeflateDecoder::new(data)
                        .take(MAX_PACKAGE)
                        .read_to_end(&mut out)?;
                    Ok(out)
                }
                m => Err(bad(&format!("{name} is compressed by method {m}"))),
            };
        }
        at += 46 + name_len + extra + comment;
    }
    Err(bad(&format!("it has no {name}")))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A Java option as its launcher reads them from IJ_JAVA_OPTIONS, quoted
/// where it needs to be.
fn quoted(arg: &str) -> String {
    if !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._=:/@-".contains(c))
    {
        return arg.to_string();
    }
    let mut out = String::from("\"");
    for c in arg.chars() {
        if matches!(c, '"' | '\\' | '$' | '`') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}
