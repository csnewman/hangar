//! Settings › a place › This Hangar, for a Hangar the app made on a
//! Proxmox: where it runs, the host name it is reached at with the
//! certificate it serves there (`WebForm`; with one it runs a registry),
//! its release, which the app moves it on from (the VM restarts into the
//! new release; its environments carry on), its web pages and whether this
//! computer's browsers trust its certificate, reconnecting it when it
//! refuses the app's token, and removing it with everything it made there.

use gpui::{
    Context, Entity, FontWeight, IntoElement, ParentElement, Render, Styled, Subscription, Task,
    Window, div, prelude::*, px,
};
use gpui_component::{h_flex, v_flex};
use hangar_proxmox::hangar::{self, Found, Made, Proxmox, Web};

use crate::palette::{self, Palette};
use crate::place::{Connection, PlaceConfig, ProxmoxPlace};
use crate::places::Places;
use crate::release::{build_of, short};
use crate::ui::{button, disabled, primary};
use crate::webform::{WebForm, WebFormEvent};

/// What the page is doing, or did.
#[derive(Debug, Clone, PartialEq)]
enum Doing {
    Nothing,
    Upgrading,
    Upgraded(String),
    Reconnecting,
    /// Giving it a host name, or taking it back to its address.
    SettingWeb,
    /// Removing asked about, waiting for Yes.
    AskingRemove,
    Removing,
}

pub struct ThisHangarView {
    places: Entity<Places>,
    place: String,
    doing: Doing,
    error: Option<String>,
    /// The release it runs, as its server says, and the latest published.
    runs: Option<String>,
    latest: Option<String>,
    /// An upgrade's or reconnecting's steps: those done, and the one under
    /// way.
    done: Vec<String>,
    now: Option<String>,
    work: Option<Task<()>>,
    /// Its certificate, as it presents it, and whether this computer's
    /// browsers trust it; whether either is being found out, and whether
    /// trusting it is under way.
    cert: Option<Vec<u8>>,
    trusted: Option<bool>,
    looking: bool,
    trusting: bool,
    trust_work: Option<Task<()>>,
    /// Which action the steps are of, so each section shows its own.
    steps_of: Doing,
    /// Whether reconnecting began with the Hangar refusing the app, so
    /// its steps show in the banner that offered it.
    reconnect_refused: bool,
    /// The host name and certificate being given, while asked for.
    web_form: Entity<WebForm>,
    editing_web: bool,
    _subs: Vec<Subscription>,
}

/// What an upgrade says as it goes.
enum Up {
    Step(String),
    Done(String),
    /// Its settings written afresh, by reconnecting or for a host name:
    /// the Hangar as it is then, the host name it was given, and what to
    /// say of it.
    Kept(Box<(Made, Found, Option<Web>, &'static str)>),
    Failed(String),
}

const CHECKING: &str = "Checking version";

impl ThisHangarView {
    pub fn new(
        places: Entity<Places>,
        place: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let web_form = cx.new(|cx| WebForm::new(window, cx));
        let subs = vec![cx.subscribe(&web_form, |_, _, _: &WebFormEvent, cx| cx.notify())];
        let mut v = ThisHangarView {
            places,
            place: place.to_string(),
            doing: Doing::Nothing,
            error: None,
            runs: None,
            latest: None,
            done: Vec::new(),
            now: None,
            work: None,
            cert: None,
            trusted: None,
            looking: false,
            trusting: false,
            trust_work: None,
            steps_of: Doing::Nothing,
            reconnect_refused: false,
            web_form,
            editing_web: false,
            _subs: subs,
        };
        v.look(cx);
        v.look_trust(cx);
        v
    }

    /// Reads the certificate the Hangar presents, the pinned one alone, and
    /// whether this computer trusts it.
    fn look_trust(&mut self, cx: &mut Context<Self>) {
        let Some((config, _)) = self.places.read(cx).get(&self.place) else {
            return;
        };
        let (url, pin) = (config.url.clone(), config.pin.clone());
        let host = crate::store::place_id(&url);
        // presented() takes an address without a port as Proxmox's (8006);
        // a Hangar's web address names none when it is HTTPS's own.
        let named = match host.strip_prefix('[') {
            Some(v6) => v6.contains("]:"),
            None => host.contains(':'),
        };
        let at = if named {
            url.clone()
        } else {
            format!("{}:443", url.trim_end_matches('/'))
        };
        self.looking = true;
        let task = cx.background_spawn(async move {
            let der = crate::api::runtime()
                .block_on(hangar::presented(&at))
                .ok()
                .filter(|d| hangar_hub::tls::fingerprint(d) == pin)?
                .to_vec();
            let trusted = crate::certtrust::trusted(&der, &host);
            Some((der, trusted))
        });
        self.trust_work = Some(cx.spawn(async move |this, cx| {
            let r = task.await;
            let _ = this.update(cx, |v, cx| {
                (v.cert, v.trusted) = match r {
                    Some((der, t)) => (Some(der), Some(t)),
                    None => (None, None),
                };
                v.looking = false;
                v.trusting = false;
                cx.notify();
            });
        }));
    }

    /// Trusts its certificate in the login keychain, or stops trusting it,
    /// macOS asking for the user's password.
    fn set_trust(&mut self, on: bool, cx: &mut Context<Self>) {
        let Some(der) = self.cert.clone() else {
            return;
        };
        self.trusting = true;
        self.error = None;
        cx.notify();
        let task = cx.background_spawn(async move {
            if on {
                crate::certtrust::trust(&der)
            } else {
                crate::certtrust::untrust(&der)
            }
        });
        self.trust_work = Some(cx.spawn(async move |this, cx| {
            let r = task.await;
            let _ = this.update(cx, |v, cx| {
                if let Err(e) = r {
                    v.error = Some(format!(
                        "Could not change the certificate's trust settings: {e}"
                    ));
                }
                v.look_trust(cx);
            });
        }));
    }

    /// Whether the Hangar refuses the app: its token, or its certificate
    /// no longer the one pinned.
    fn refused(&self, cx: &gpui::App) -> bool {
        self.places
            .read(cx)
            .get(&self.place)
            .is_some_and(|(_, s)| match &s.connection {
                Connection::SignIn => true,
                Connection::Offline { error } => error.contains("certificate"),
                _ => false,
            })
    }

    /// Reconnects it through Proxmox with the token kept for it: the latest
    /// release installed if it boots another, then a new access token and
    /// certificate given to it, each step said as it goes.
    fn reconnect(&mut self, cx: &mut Context<Self>) {
        let Some((_, pve, made)) = self.made(cx) else {
            self.error = Some("No Proxmox token is stored for this place.".into());
            cx.notify();
            return;
        };
        let web = self.places.read(cx).web(&self.place);
        self.reconnect_refused = self.refused(cx);
        self.doing = Doing::Reconnecting;
        self.steps_of = Doing::Reconnecting;
        self.error = None;
        self.done.clear();
        self.now = Some("Finding the VM".into());
        cx.notify();
        let dir = cache_dir();
        let (tx, rx) = async_channel::unbounded::<Up>();
        let work = cx.background_spawn(async move {
            let found = match crate::api::runtime().block_on(pve.hangars()) {
                Ok(f) => f,
                Err(e) => {
                    let _ = tx.send_blocking(Up::Failed(format!("Could not reconnect: {e}")));
                    return;
                }
            };
            let Some(at) = found
                .into_iter()
                .find(|f| f.vmid == made.vmid && f.prefix == made.prefix)
            else {
                let _ = tx.send_blocking(Up::Failed(format!(
                    "VM {} ({}-hangar) was not found on the Proxmox.",
                    made.vmid, made.prefix
                )));
                return;
            };
            let _ = tx.send_blocking(Up::Step("Checking the latest release".into()));
            let image = format!("{}:latest", hangar::RELEASE_ISO_IMAGE);
            let latest = match hangar::release_version(&image) {
                Ok(v) => v,
                Err(e) => {
                    let _ =
                        tx.send_blocking(Up::Failed(format!("Could not check for updates: {e}")));
                    return;
                }
            };
            let release = if hangar::release_key(&latest) == at.release {
                None
            } else {
                let _ = tx.send_blocking(Up::Step("Downloading release".into()));
                match hangar::fetch_release(&image, &dir) {
                    Ok(r) => {
                        let size = std::fs::metadata(&r.file)
                            .map(|m| m.len() >> 20)
                            .unwrap_or(0);
                        let _ = tx.send_blocking(Up::Step(format!(
                            "Downloaded release {} ({size} MB)",
                            short(&r.version)
                        )));
                        Some(r)
                    }
                    Err(e) => {
                        let _ = tx.send_blocking(Up::Failed(format!("Download failed: {e}")));
                        return;
                    }
                }
            };
            let say = tx.clone();
            let (isos, vmid) = (at.isos.clone(), at.vmid);
            let r = crate::api::runtime().block_on(pve.reconnect(
                &at,
                release.as_ref(),
                &crate::addplace::proxmox::admin_name(),
                web.as_ref(),
                &move |s| {
                    let line = match s {
                        hangar::Step::Uploading { name } => format!("Uploading {name} to {isos}"),
                        hangar::Step::Attaching { name } => {
                            format!("Attaching {name} to VM {vmid}")
                        }
                        hangar::Step::Restarting => "Restarting VM".into(),
                        hangar::Step::Starting => "Starting VM".into(),
                        hangar::Step::Address => "Waiting for IP address".into(),
                        hangar::Step::Settings => {
                            "Applying new access token and certificate".into()
                        }
                        hangar::Step::Answering { url } => format!("Waiting for {url}"),
                        hangar::Step::Making { .. } => String::new(),
                    };
                    let _ = say.send_blocking(Up::Step(line));
                },
            ));
            let _ = tx.send_blocking(match r {
                Ok(m) => Up::Kept(Box::new((m, at, web, "Reconnected"))),
                Err(e) => Up::Failed(format!("Could not reconnect: {e}")),
            });
        });
        self.work = Some(self.follow(rx, work, cx));
    }

    /// Gives the Hangar the host name and certificate given (web), or
    /// takes it back to its address (none), through Proxmox, keeping its
    /// access token, each step said as it goes.
    fn set_web(&mut self, web: Option<Web>, cx: &mut Context<Self>) {
        let Some((_, pve, made)) = self.made(cx) else {
            self.error = Some("No Proxmox token is stored for this place.".into());
            cx.notify();
            return;
        };
        let Some(token) = self.places.read(cx).token(&self.place) else {
            self.error = Some("No access token is stored for this place.".into());
            cx.notify();
            return;
        };
        self.doing = Doing::SettingWeb;
        self.steps_of = Doing::SettingWeb;
        self.editing_web = false;
        self.error = None;
        self.done.clear();
        self.now = Some("Finding the VM".into());
        cx.notify();
        let (tx, rx) = async_channel::unbounded::<Up>();
        let work = cx.background_spawn(async move {
            let found = match crate::api::runtime().block_on(pve.hangars()) {
                Ok(f) => f,
                Err(e) => {
                    let _ = tx.send_blocking(Up::Failed(format!("Could not reach Proxmox: {e}")));
                    return;
                }
            };
            let Some(at) = found
                .into_iter()
                .find(|f| f.vmid == made.vmid && f.prefix == made.prefix)
            else {
                let _ = tx.send_blocking(Up::Failed(format!(
                    "VM {} ({}-hangar) was not found on the Proxmox.",
                    made.vmid, made.prefix
                )));
                return;
            };
            let say = tx.clone();
            let r = crate::api::runtime().block_on(pve.set_web(
                &at,
                &crate::addplace::proxmox::admin_name(),
                &token,
                web.as_ref(),
                &move |s| {
                    let line = match s {
                        hangar::Step::Address => "Waiting for IP address".into(),
                        hangar::Step::Settings => "Applying host name and certificate".into(),
                        hangar::Step::Answering { url } => format!("Waiting for {url}"),
                        _ => String::new(),
                    };
                    let _ = say.send_blocking(Up::Step(line));
                },
            ));
            let said = if web.is_some() {
                "Host name set"
            } else {
                "Reached at its address"
            };
            let _ = tx.send_blocking(match r {
                Ok(m) => Up::Kept(Box::new((m, at, web, said))),
                Err(e) => Up::Failed(format!("Could not change the host name: {e}")),
            });
        });
        self.work = Some(self.follow(rx, work, cx));
    }

    /// Follows an upgrade or reconnecting, step by step.
    fn follow(
        &mut self,
        rx: async_channel::Receiver<Up>,
        work: Task<()>,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        cx.spawn(async move |this, cx| {
            let _work = work;
            while let Ok(m) = rx.recv().await {
                let over = matches!(m, Up::Done(_) | Up::Kept(_) | Up::Failed(_));
                let _ = this.update(cx, |v, cx| {
                    let finished = v.now.take();
                    match m {
                        Up::Step(line) if line.starts_with("Downloaded") => v.done.push(line),
                        Up::Step(line) => {
                            v.done.extend(finished.filter(|f| {
                                !f.starts_with("Downloading") && !f.starts_with("Checking the")
                            }));
                            v.now = Some(line);
                        }
                        Up::Done(version) => {
                            v.done.extend(finished);
                            v.now = Some(CHECKING.into());
                            v.doing = Doing::Upgraded(version);
                            v.look(cx);
                        }
                        Up::Kept(b) => {
                            let (made, at, web, said) = *b;
                            v.done.extend(finished);
                            v.kept(made, at, web, said, cx);
                        }
                        Up::Failed(e) => {
                            v.doing = Doing::Nothing;
                            v.error = Some(e);
                        }
                    }
                    cx.notify();
                });
                if over {
                    return;
                }
            }
        })
    }

    /// Keeps the place as its settings were written: its token and pin, its
    /// host name, and its address, should it have moved.
    fn kept(
        &mut self,
        made: Made,
        at: Found,
        web: Option<Web>,
        said: &str,
        cx: &mut Context<Self>,
    ) {
        let places = self.places.read(cx);
        let Some((config, _)) = places.get(&self.place) else {
            return;
        };
        let (name, mut place) = (
            config.name.clone(),
            config.proxmox.clone().unwrap_or_default(),
        );
        let token = places.proxmox_token(&self.place).unwrap_or_default();
        place.vmid = at.vmid;
        let old = self.place.clone();
        let r = self.places.update(cx, |p, cx| {
            p.add_made(&name, &made, place, &token, web.as_ref(), cx)
        });
        self.doing = Doing::Nothing;
        match r {
            Ok(id) => {
                if id != old {
                    self.places.update(cx, |p, cx| p.moved(&old, &id, cx));
                    self.place = id;
                }
                self.done.push(said.to_string());
                self.look(cx);
                self.look_trust(cx);
            }
            Err(e) => self.error = Some(e),
        }
    }

    /// Asks the Hangar what it runs, and the registry what the latest is.
    fn look(&mut self, cx: &mut Context<Self>) {
        let client = self.places.read(cx).client(&self.place);
        let task = cx.background_spawn(async move {
            let runs = client
                .and_then(|c| c.version().ok())
                .map(|v| build_of(&v.server).to_string());
            let latest = crate::release::latest().ok();
            (runs, latest)
        });
        self.work = Some(cx.spawn(async move |this, cx| {
            let (runs, latest) = task.await;
            let _ = this.update(cx, |v, cx| {
                v.runs = runs;
                v.latest = latest;
                if let Some(l) = v.latest.clone() {
                    v.places.update(cx, |p, cx| p.learnt_release(l, cx));
                }
                // An upgrade ends once the Hangar says which release it runs.
                if v.now.as_deref() == Some(CHECKING)
                    && let Doing::Upgraded(want) = &v.doing
                {
                    v.now = None;
                    match &v.runs {
                        Some(r) if want.starts_with(r.as_str()) || r.starts_with(want.as_str()) => {
                            v.done.push(format!("Running {}", short(r)))
                        }
                        Some(r) => {
                            v.error = Some(format!(
                                "Running {}, not {}. The new version may have failed to start.",
                                short(r),
                                short(want)
                            ))
                        }
                        None => v.error = Some("Could not read the version.".into()),
                    }
                }
                cx.notify();
            });
        }));
    }

    /// The place, and what the app keeps of the VM: the Proxmox to reach
    /// and its token.
    fn made(&self, cx: &gpui::App) -> Option<(PlaceConfig, Proxmox, Made)> {
        let places = self.places.read(cx);
        let (config, _) = places.get(&self.place)?;
        let at = config.proxmox.clone()?;
        let token = places.proxmox_token(&self.place)?;
        let pve = Proxmox::new(&at.url, &token, &at.fingerprint).ok()?;
        let made = Made {
            node: at.node,
            vmid: at.vmid,
            isos: at.isos,
            pool: at.pool,
            prefix: at.prefix,
            address: crate::store::place_id(&config.url)
                .parse()
                .unwrap_or(std::net::Ipv4Addr::UNSPECIFIED),
            url: config.url.clone(),
            fingerprint: config.pin.clone(),
            token: String::new(),
        };
        Some((config.clone(), pve, made))
    }

    fn upgrade(&mut self, cx: &mut Context<Self>) {
        let Some((_, pve, made)) = self.made(cx) else {
            self.error = Some("No Proxmox token is stored for this place.".into());
            cx.notify();
            return;
        };
        self.doing = Doing::Upgrading;
        self.steps_of = Doing::Upgrading;
        self.error = None;
        self.done.clear();
        self.now = Some("Downloading release".into());
        cx.notify();
        let dir = cache_dir();
        let (tx, rx) = async_channel::unbounded::<Up>();
        let work = cx.background_spawn(async move {
            let image = format!("{}:latest", hangar::RELEASE_ISO_IMAGE);
            let release = match hangar::fetch_release(&image, &dir) {
                Ok(r) => r,
                Err(e) => {
                    let _ = tx.send_blocking(Up::Failed(format!("Download failed: {e}")));
                    return;
                }
            };
            let size = std::fs::metadata(&release.file)
                .map(|m| m.len() >> 20)
                .unwrap_or(0);
            let _ = tx.send_blocking(Up::Step(format!(
                "Downloaded release {} ({size} MB)",
                short(&release.version)
            )));
            let say = tx.clone();
            let (isos, vmid, url) = (made.isos.clone(), made.vmid, made.url.clone());
            let r = crate::api::runtime().block_on(pve.upgrade(&made, &release, &move |s| {
                let line = match s {
                    hangar::Step::Uploading { name } => format!("Uploading {name} to {isos}"),
                    hangar::Step::Attaching { name } => format!("Attaching {name} to VM {vmid}"),
                    hangar::Step::Restarting => "Restarting VM".into(),
                    _ => format!("Waiting for {url}"),
                };
                let _ = say.send_blocking(Up::Step(line));
            }));
            let _ = tx.send_blocking(match r {
                Ok(()) => Up::Done(release.version),
                Err(e) => Up::Failed(e.to_string()),
            });
        });
        self.work = Some(self.follow(rx, work, cx));
    }

    fn remove(&mut self, cx: &mut Context<Self>) {
        let Some((_, pve, made)) = self.made(cx) else {
            self.error = Some("No Proxmox token is stored for this place.".into());
            cx.notify();
            return;
        };
        self.doing = Doing::Removing;
        self.error = None;
        cx.notify();
        let task = cx.background_spawn(async move {
            crate::api::runtime()
                .block_on(pve.remove(&made))
                .map_err(|e| e.to_string())
        });
        let place = self.place.clone();
        self.work = Some(cx.spawn(async move |this, cx| {
            let r = task.await;
            let _ = this.update(cx, |v, cx| match r {
                Ok(()) => {
                    v.places.update(cx, |p, cx| p.forget(&place, cx));
                    v.doing = Doing::Nothing;
                    cx.notify();
                }
                Err(e) => {
                    v.doing = Doing::Nothing;
                    v.error = Some(e);
                    cx.notify();
                }
            });
        }));
    }
}

/// Where the app keeps a release it fetched to upload.
fn cache_dir() -> std::path::PathBuf {
    crate::store::Dirs::user()
        .map(|d| d.cache.join("proxmox-release"))
        .unwrap_or_else(|| std::env::temp_dir().join("hangar-proxmox-release"))
}

/// Its VM, and its size when the app made it.
fn vm_line(at: &ProxmoxPlace) -> String {
    let mut s = format!("{} {}-hangar", at.vmid, at.prefix);
    if at.cores > 0 {
        s += &format!(
            " · {} vCPUs · {} GB RAM · {} GB disk",
            at.cores,
            at.memory_mib / 1024,
            at.data_gib
        );
    }
    s
}

impl Render for ThisHangarView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette::of(cx);
        let places = self.places.read(cx);
        let Some((config, _)) = places.get(&self.place) else {
            return v_flex().child(div().text_color(p.muted).child("Removed."));
        };
        let Some(at) = config.proxmox.clone() else {
            return v_flex();
        };
        let name = config.name.clone();
        let row = |k: &str, v: String, p: &Palette| {
            h_flex()
                .max_w(px(560.))
                .gap(px(8.))
                .child(div().flex_none().text_color(p.muted).child(k.to_string()))
                .child(
                    div().flex_1().min_w_0().flex().justify_end().child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .child(v),
                    ),
                )
        };
        // What this page has looked up, else what the app knows already.
        let (runs, latest) = {
            let places = self.places.read(cx);
            let server = places
                .get(&self.place)
                .and_then(|(_, s)| s.server.as_deref());
            (
                self.runs
                    .clone()
                    .or_else(|| server.map(|s| build_of(s).to_string())),
                self.latest
                    .clone()
                    .or_else(|| places.latest_release().map(str::to_string)),
            )
        };
        let newer = match (&runs, &latest) {
            (Some(r), Some(l)) => crate::release::outdated(r, l),
            _ => false,
        };
        let (done, now) = (self.done.clone(), self.now.clone());
        let (release_note, release_aside) = match (&self.doing, &runs, &latest) {
            (Doing::Upgrading, ..) => ("Upgrading…".to_string(), None),
            (Doing::Upgraded(v), ..) => (format!("Upgraded to {}", short(v)), None),
            (_, Some(r), Some(l)) if newer => (
                format!("Update available: {}", short(l)),
                Some(format!(" · installed {}", short(r))),
            ),
            (_, Some(r), Some(_)) => (short(r), Some(" · up to date".to_string())),
            (_, Some(r), None) => (short(r), None),
            _ => ("Checking for updates…".into(), None),
        };
        let refused = self.refused(cx);
        let url = config.url.clone();
        let fingerprint = hangar::show_fingerprint(&config.pin);
        let fingerprint = format!(
            "{}…:{}",
            &fingerprint[..fingerprint.len().min(6)],
            &fingerprint[fingerprint.len().saturating_sub(2)..]
        );
        let reconnecting = self.doing == Doing::Reconnecting;
        let banner = refused || (reconnecting && self.reconnect_refused);
        let steps = |done: &[String], now: &Option<String>, p: &Palette| {
            v_flex()
                .mt(px(6.))
                .gap(px(2.))
                .text_size(px(11.5))
                .children(done.iter().map(|l| div().child(format!("✓ {l}"))))
                .when_some(now.clone(), |d, n| {
                    d.child(div().text_color(p.muted).child(format!("◌ {n}")))
                })
        };
        let trust_row = {
            let (state, action) = match (self.trusted, self.trusting) {
                (_, true) => ("Waiting for macOS…", None),
                (Some(true), _) => ("Trusted by this Mac", Some(("Remove Trust", false))),
                (Some(false), _) => ("Not trusted", Some(("Trust in Keychain…", true))),
                (None, _) if self.looking => ("Checking…", None),
                (None, _) => ("Unknown", None),
            };
            h_flex()
                .max_w(px(560.))
                .gap(px(8.))
                .child(div().flex_none().text_color(p.muted).child("Browser trust"))
                .child(
                    div().flex_1().min_w_0().flex().justify_end().child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .child(state),
                    ),
                )
                .when_some(action, |d, (label, on)| {
                    d.child(
                        button("hangar-trust", label, &p)
                            .on_click(cx.listener(move |this, _, _, cx| this.set_trust(on, cx))),
                    )
                })
        };
        let web_row = {
            let (places, place) = (self.places.clone(), self.place.clone());
            h_flex()
                .max_w(px(560.))
                .gap(px(8.))
                .child(div().flex_none().text_color(p.muted).child("Web interface"))
                .child(
                    div().flex_1().min_w_0().flex().justify_end().child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .child(url.clone()),
                    ),
                )
                .child(if refused {
                    disabled("hangar-open-web", "Open in Browser", &p).into_any_element()
                } else {
                    button("hangar-open-web", "Open in Browser", &p)
                        .on_click(move |_, _, cx| Places::open_web(&places, &place, "/", cx))
                        .into_any_element()
                })
        };
        v_flex()
            .gap(px(6.))
            .when(banner, |d| {
                d.child(
                    h_flex()
                        .max_w(px(560.))
                        .gap(px(10.))
                        .p(px(8.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(p.bad)
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(div().font_weight(FontWeight::SEMIBOLD).child(if reconnecting {
                                    "Reconnecting…"
                                } else {
                                    "Access token not accepted"
                                }))
                                .child(div().text_size(px(11.)).text_color(p.muted).child(
                                    "The Hangar did not accept this Mac's access token or certificate. Reconnect creates new ones through Proxmox. Environments and data are kept.",
                                ))
                                .when(reconnecting, |d| d.child(steps(&done, &now, &p))),
                        )
                        .child(if reconnecting
                            || matches!(self.doing, Doing::Removing | Doing::SettingWeb)
                        {
                            disabled("hangar-reconnect", "Reconnect", &p)
                        } else {
                            primary("hangar-reconnect", "Reconnect", &p)
                                .on_click(cx.listener(|this, _, _, cx| this.reconnect(cx)))
                        }),
                )
            })
            .child(section("Deployment", &p))
            .child(row(
                "Proxmox",
                format!("{} · node {}", crate::store::place_id(&at.url), at.node),
                &p,
            ))
            .child(row("VM", vm_line(&at), &p))
            .child(row("Address", config.url.clone(), &p))
            .child(row("Certificate", format!("Pinned · SHA-256 {fingerprint}"), &p))
            .child(row("Prefix", at.prefix.clone(), &p))
            .when(!at.disks.is_empty(), |d| d.child(row("Disk storage", at.disks.clone(), &p)))
            .child(row("ISO storage", at.isos.clone(), &p))
            .when(!at.network.is_empty(), |d| d.child(row("Network", at.network.clone(), &p)))
            .child(row("Pool", at.pool.clone(), &p))
            .child(section("Host Name", &p))
            .child(self.host_name(&at, &done, &now, &p, cx))
            .child(section("Web Access", &p))
            .child(web_row)
            .child(trust_row)
            .child(div().max_w(px(560.)).text_size(px(11.)).text_color(p.muted).child(
                "Opening the web interface from the app signs the browser in. Browsers warn about the certificate until it is trusted; trusting it adds it to the login keychain, and macOS asks for your password. Set a password under Account to sign in from other devices.",
            ))
            .child(section("Version", &p))
            .child(
                h_flex()
                    .gap(px(10.))
                    .p(px(8.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(if newer { p.accent } else { p.border })
                    .when(newer, |d| d.bg(p.accent_soft))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                h_flex()
                                    .child(div().font_weight(FontWeight::SEMIBOLD).child(release_note))
                                    .when_some(release_aside, |d, a| {
                                        d.child(div().text_color(p.muted).child(a))
                                    }),
                            )
                            .child(div().text_size(px(11.)).text_color(p.muted).child(
                                "The VM restarts during an upgrade; environments keep running. If the new version fails to start, the previous version is restored.",
                            ))
                            .when(
                                self.steps_of == Doing::Upgrading
                                    && (!done.is_empty() || now.is_some()),
                                |d| d.child(steps(&done, &now, &p)),
                            ),
                    )
                    .child(match self.doing {
                        Doing::Upgrading
                        | Doing::Removing
                        | Doing::Reconnecting
                        | Doing::SettingWeb => disabled("hangar-upgrade", "Upgrade", &p),
                        _ if newer => primary("hangar-upgrade", "Upgrade", &p)
                            .on_click(cx.listener(|this, _, _, cx| this.upgrade(cx))),
                        _ => button("hangar-upgrade", "Reinstall", &p)
                            .on_click(cx.listener(|this, _, _, cx| this.upgrade(cx))),
                    }),
            )
            .when(!banner, |d| {
                d.child(section("Connection", &p)).child(
                    h_flex()
                        .gap(px(10.))
                        .p(px(8.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(p.border)
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(div().font_weight(FontWeight::SEMIBOLD).child(
                                    if reconnecting {
                                        "Reconnecting…"
                                    } else {
                                        "Reconnect"
                                    },
                                ))
                                .child(div().text_size(px(11.)).text_color(p.muted).child(
                                    "Rewrites the Hangar's settings through Proxmox and creates a new access token and certificate for this Mac. Use it when the Hangar fails to start or does not respond. Environments and data are kept. The previous access token stops working.",
                                ))
                                .when(
                                    self.steps_of == Doing::Reconnecting
                                        && (!done.is_empty() || now.is_some()),
                                    |d| d.child(steps(&done, &now, &p)),
                                ),
                        )
                        .child(match self.doing {
                            Doing::Upgrading
                            | Doing::Removing
                            | Doing::Reconnecting
                            | Doing::SettingWeb => disabled("hangar-reconnect", "Reconnect", &p),
                            _ => button("hangar-reconnect", "Reconnect", &p)
                                .on_click(cx.listener(|this, _, _, cx| this.reconnect(cx))),
                        }),
                )
            })
            .child(section("Remove", &p))
            .child(match self.doing {
                Doing::AskingRemove => h_flex()
                    .gap(px(8.))
                    .p(px(8.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(p.bad)
                    .child(div().flex_1().min_w_0().child(format!(
                        "Remove {name}? VM {}, all environment VMs and their disks, and all ISOs prefixed {}- will be deleted from Proxmox. This cannot be undone.",
                        at.vmid, at.prefix
                    )))
                    .child(
                        button("hangar-remove-no", "Cancel", &p).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.doing = Doing::Nothing;
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        crate::ui::styled_button(
                            "hangar-remove-yes",
                            "Remove",
                            p.bad,
                            p.bad,
                            p.on_accent,
                            p.bad.opacity(0.88),
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.remove(cx))),
                    )
                    .into_any_element(),
                Doing::Removing => h_flex()
                    .text_color(p.muted)
                    .child(format!("Removing {name}…"))
                    .into_any_element(),
                _ => h_flex()
                    .id("hangar-remove")
                    .gap(px(8.))
                    .px(px(6.))
                    .py(px(3.))
                    .rounded(px(5.))
                    .border_1()
                    .border_color(p.border)
                    .cursor_pointer()
                    .hover(|d| d.bg(p.surface_2))
                    .child(
                        div()
                            .flex_none()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.bad)
                            .child(format!("Remove {name}…")),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .justify_end()
                            .child(div().min_w_0().truncate().text_size(px(10.5)).text_color(p.muted).child(format!(
                                "Deletes the VM, its environments and all ISOs prefixed {}-",
                                at.prefix
                            ))),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.doing = Doing::AskingRemove;
                        cx.notify();
                    }))
                    .into_any_element(),
            })
            .when_some(self.error.clone(), |d, e| {
                d.child(div().text_color(p.bad).child(e))
            })
    }
}

impl ThisHangarView {
    /// The host name it is reached at and its registry's, or that it is
    /// reached at its address and has none; giving it one, replacing its
    /// certificate, or taking it back to its address.
    fn host_name(
        &self,
        at: &ProxmoxPlace,
        done: &[String],
        now: &Option<String>,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let setting = self.doing == Doing::SettingWeb;
        let idle = matches!(self.doing, Doing::Nothing | Doing::Upgraded(_));
        let web = at.web.clone();
        let line = |k: &str, v: String| {
            h_flex()
                .max_w(px(560.))
                .gap(px(8.))
                .child(div().flex_none().text_color(p.muted).child(k.to_string()))
                .child(
                    div().flex_1().min_w_0().flex().justify_end().child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .child(v),
                    ),
                )
        };
        let open = |label: &'static str, id: &'static str, web: Option<crate::place::WebPlace>| {
            button(id, label, p).on_click(cx.listener(move |this, _, window, cx| {
                if let Some(w) = &web {
                    this.web_form
                        .update(cx, |f, cx| f.set(&w.host, &w.style, window, cx));
                }
                this.editing_web = true;
                this.error = None;
                cx.notify();
            }))
        };
        let can_apply = matches!(self.web_form.read(cx).web(cx), Some(Ok(_)));
        v_flex()
            .gap(px(6.))
            .child(match &web {
                Some(w) => line("Host name", w.host.clone()),
                None => line("Host name", "None · reached at its address".into()),
            })
            .when_some(web.clone(), |d, w| {
                let registry = hangar::Web {
                    host: w.host.clone(),
                    style: w.style.clone(),
                    ..Default::default()
                }
                .registry();
                d.child(line("Registry", registry))
            })
            .when(web.is_none(), |d| {
                d.child(div().max_w(px(560.)).text_size(px(11.)).text_color(p.muted).child(
                    "With a host name the Hangar is reached by name and runs a registry. Give it a certificate that covers the name, such as one for *.<your domain>; your DNS points the names at the Hangar's address.",
                ))
            })
            .when(!self.editing_web && !setting, |d| {
                d.child(
                    h_flex()
                        .gap(px(8.))
                        .when(idle, |d| match &web {
                            Some(_) => d
                                .child(open("Replace Certificate…", "hangar-web-replace", web.clone()))
                                .child(
                                    button("hangar-web-off", "Use Its Address", p).on_click(
                                        cx.listener(|this, _, _, cx| this.set_web(None, cx)),
                                    ),
                                ),
                            None => d.child(open("Set Host Name…", "hangar-web-set", None)),
                        }),
                )
            })
            .when(self.editing_web, |d| {
                d.child(
                    v_flex()
                        .max_w(px(560.))
                        .gap(px(8.))
                        .p(px(10.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(p.border)
                        .child(self.web_form.clone())
                        .child(
                            h_flex()
                                .gap(px(8.))
                                .justify_end()
                                .child(button("hangar-web-cancel", "Cancel", p).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.editing_web = false;
                                        cx.notify();
                                    }),
                                ))
                                .child(if can_apply && idle {
                                    primary("hangar-web-apply", "Apply", p).on_click(cx.listener(
                                        |this, _, _, cx| {
                                            if let Some(Ok(w)) = this.web_form.read(cx).web(cx) {
                                                this.set_web(Some(w), cx);
                                            }
                                        },
                                    ))
                                } else {
                                    disabled("hangar-web-apply", "Apply", p)
                                }),
                        ),
                )
            })
            .when(
                self.steps_of == Doing::SettingWeb && (!done.is_empty() || now.is_some()),
                |d| {
                    d.child(
                        v_flex()
                            .gap(px(2.))
                            .text_size(px(11.5))
                            .children(done.iter().map(|l| div().child(format!("✓ {l}"))))
                            .when_some(now.clone(), |d, n| {
                                d.child(div().text_color(p.muted).child(format!("◌ {n}")))
                            }),
                    )
                },
            )
    }
}

fn section(title: &str, p: &Palette) -> gpui::Div {
    div()
        .mt(px(6.))
        .text_size(px(10.5))
        .text_color(p.muted)
        .child(title.to_uppercase())
}
