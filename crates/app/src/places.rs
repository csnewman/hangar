//! Every place the app knows, as the window sees them: each one's
//! connection running on its own thread, its updates brought into the app,
//! and what is known of it kept on disk.

use std::sync::Arc;
use std::time::Duration;

use gpui::{App, AppContext, Context, Entity, Task};

use crate::api::{self, Client};
use crate::model::Action;
use crate::place::{self, Connection, Connector, PlaceConfig, PlaceState, ProxmoxPlace, Update};
use crate::store::{self, Dirs, Tokens};

/// How long changes wait before what is known is written to disk, so a
/// burst of them is one write.
const SAVE_AFTER: Duration = Duration::from_secs(2);

/// How long after the app starts the latest release is first looked up,
/// how often again, how soon after a failed lookup, and how often it is
/// seen whether the app has made a Hangar to look it up for.
const RELEASES_FIRST: Duration = Duration::from_secs(10);
const RELEASES_EVERY: Duration = Duration::from_secs(6 * 3600);
const RELEASES_RETRY: Duration = Duration::from_secs(15 * 60);
const RELEASES_IDLE: Duration = Duration::from_secs(60);

struct Link {
    client: Option<Client>,
    _connector: Option<Connector>,
    dirty: bool,
}

pub struct Places {
    dirs: Option<Dirs>,
    tokens: Arc<dyn Tokens>,
    /// Places not kept in the list, given for this run only.
    transient: Vec<String>,
    places: Vec<(PlaceConfig, PlaceState)>,
    links: Vec<Link>,
    updates: async_channel::Sender<(String, Update)>,
    saving: Option<Task<()>>,
    /// Whether places connect: not for one made by offline.
    connects: bool,
    /// Places moved to another ID this run (from, to), for views that
    /// still hold the one they had.
    moves: Vec<(String, String)>,
    /// The latest published release of a Hangar the app makes, looked up
    /// while the app has made one.
    latest_release: Option<String>,
    _releases: Option<Task<()>>,
    /// A failed action, to be shown.
    pub error: Option<String>,
}

impl Places {
    /// The places listed in dirs, and transient ones besides, each
    /// connecting with its token from tokens.
    pub fn new(
        dirs: Option<Dirs>,
        tokens: Arc<dyn Tokens>,
        transient: Vec<PlaceConfig>,
        cx: &mut Context<Self>,
    ) -> Self {
        let (tx, rx) = async_channel::unbounded::<(String, Update)>();
        cx.spawn(async move |this, cx| {
            while let Ok((id, u)) = rx.recv().await {
                let gone = this
                    .update(cx, |p: &mut Places, cx| p.apply(&id, u, cx))
                    .is_err();
                if gone {
                    return;
                }
            }
        })
        .detach();
        let mut listed = dirs
            .as_ref()
            .and_then(|d| d.places().ok())
            .unwrap_or_default();
        let transient_ids = transient.iter().map(|p| p.id.clone()).collect();
        listed.retain(|p| !transient.iter().any(|t| t.id == p.id));
        listed.extend(transient);
        let mut this = Places {
            dirs,
            tokens,
            transient: transient_ids,
            connects: true,
            moves: vec![],
            latest_release: None,
            _releases: None,
            places: vec![],
            links: vec![],
            updates: tx,
            saving: None,
            error: None,
        };
        for config in listed {
            this.add_listed(config);
        }
        this._releases = Some(Self::watch_releases(cx));
        this
    }

    /// Looks up the latest published release now and then, while the app
    /// has made a Hangar and places connect.
    fn watch_releases(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            let mut wait = RELEASES_FIRST;
            loop {
                cx.background_executor().timer(wait).await;
                let Ok(wanted) = this.update(cx, |p, _| {
                    p.connects && p.places.iter().any(|(c, _)| c.proxmox.is_some())
                }) else {
                    return;
                };
                if !wanted {
                    wait = RELEASES_IDLE;
                    continue;
                }
                let latest = cx
                    .background_spawn(async { crate::release::latest().ok() })
                    .await;
                wait = match latest {
                    Some(v) => {
                        if this.update(cx, |p, cx| p.learnt_release(v, cx)).is_err() {
                            return;
                        }
                        RELEASES_EVERY
                    }
                    None => RELEASES_RETRY,
                };
            }
        })
    }

    /// The latest published release, as last learnt.
    pub fn latest_release(&self) -> Option<&str> {
        self.latest_release.as_deref()
    }

    /// Takes the latest published release, as the lookup or This Hangar's
    /// page finds it.
    pub fn learnt_release(&mut self, version: String, cx: &mut Context<Self>) {
        if self.latest_release.as_deref() != Some(version.as_str()) {
            self.latest_release = Some(version);
            cx.notify();
        }
    }

    /// The release a Hangar the app made can be updated to, when it runs
    /// another, as its server last said.
    pub fn update_for(&self, id: &str) -> Option<String> {
        let (config, state) = self.get(id)?;
        config.proxmox.as_ref()?;
        let latest = self.latest_release.as_deref()?;
        let runs = crate::release::build_of(state.server.as_deref()?);
        crate::release::outdated(runs, latest).then(|| latest.to_string())
    }

    /// Places that never connect: what was last known of each, and
    /// changes to the list, without the network. For tests.
    pub fn offline(tokens: Arc<dyn Tokens>, cx: &mut Context<Self>) -> Self {
        let mut p = Places::new(None, tokens, vec![], cx);
        p.connects = false;
        p
    }

    /// Adds a place for this run alone, kept out of the list: one a
    /// snapshot draws.
    pub fn add_for_run(&mut self, config: PlaceConfig, cx: &mut Context<Self>) {
        self.transient.push(config.id.clone());
        self.add_listed(config);
        cx.notify();
    }

    fn add_listed(&mut self, config: PlaceConfig) {
        let state = self
            .dirs
            .as_ref()
            .and_then(|d| PlaceState::load(&d.cache, &config.id))
            .unwrap_or_default();
        self.places.push((config, state));
        self.links.push(Link {
            client: None,
            _connector: None,
            dirty: false,
        });
        self.connect(self.places.len() - 1);
    }

    /// Makes a place's connection again now, rather than when the wait
    /// after its last failure ends.
    pub fn retry(&mut self, place: &str, cx: &mut Context<Self>) {
        if !self.connects {
            return;
        }
        if let Some(i) = self.places.iter().position(|(c, _)| c.id == place) {
            self.connect(i);
            cx.notify();
        }
    }

    /// Makes every place's connection again now, as after the machine
    /// slept: one waiting out a dead stream or a retry would be stale
    /// until its timer ran out.
    pub fn reconnect(&mut self, cx: &mut Context<Self>) {
        if !self.connects {
            return;
        }
        for i in 0..self.places.len() {
            self.connect(i);
        }
        cx.notify();
    }

    /// Starts a place's connection, with the token it has.
    fn connect(&mut self, i: usize) {
        let (config, state) = &mut self.places[i];
        let Some(token) = self.tokens.get(&config.id) else {
            state.connection = Connection::SignIn;
            self.links[i] = Link {
                client: None,
                _connector: None,
                dirty: false,
            };
            return;
        };
        if !config.pin.is_empty() {
            api::pin(&config.url, &config.pin);
        }
        let client = Client::new(&config.url, &token);
        if !self.connects {
            self.links[i] = Link {
                client: Some(client),
                _connector: None,
                dirty: false,
            };
            return;
        }
        let tx = self.updates.clone();
        let id = config.id.clone();
        let connector = place::connect(client.clone(), move |u| {
            tx.send_blocking((id.clone(), u)).is_ok()
        });
        self.links[i] = Link {
            client: Some(client),
            _connector: Some(connector),
            dirty: false,
        };
    }

    /// Takes what a place's connection says: its connection, who is signed
    /// in, and its environments.
    pub fn apply(&mut self, id: &str, u: Update, cx: &mut Context<Self>) {
        let Some(i) = self.places.iter().position(|(c, _)| c.id == id) else {
            return;
        };
        let keeps = !matches!(u, Update::Connection(_));
        self.places[i].1.apply(u);
        if keeps {
            self.links[i].dirty = true;
            self.save_soon(cx);
        }
        cx.notify();
    }

    fn save_soon(&mut self, cx: &mut Context<Self>) {
        if self.saving.is_some() || self.dirs.is_none() {
            return;
        }
        self.saving = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_AFTER).await;
            let _ = this.update(cx, |p: &mut Places, _| {
                p.saving = None;
                p.save();
            });
        }));
    }

    fn save(&mut self) {
        let Some(dirs) = &self.dirs else { return };
        for (i, (config, state)) in self.places.iter().enumerate() {
            if std::mem::take(&mut self.links[i].dirty) {
                let _ = state.save(&dirs.cache, &config.id);
            }
        }
    }

    pub fn list(&self) -> &[(PlaceConfig, PlaceState)] {
        &self.places
    }

    pub fn get(&self, id: &str) -> Option<&(PlaceConfig, PlaceState)> {
        self.places.iter().find(|(c, _)| c.id == id)
    }

    /// Adds a server place, or signs an existing one in again, with an
    /// access token, and connects to it.
    pub fn add_server(
        &mut self,
        url: &str,
        token: &str,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        let url = store::normalise_url(url).ok_or("Invalid address. Enter a host name or URL.")?;
        let token = token.trim();
        if token.is_empty() {
            return Err("Enter an access token. Create one on the server's Account page.".into());
        }
        let id = store::place_id(&url);
        self.tokens.set(&id, token)?;
        match self.places.iter().position(|(c, _)| c.id == id) {
            Some(i) => {
                self.places[i].0.url = url;
                self.connect(i);
            }
            None => {
                let name = id.split(':').next().unwrap_or(&id).to_string();
                self.add_listed(PlaceConfig {
                    id: id.clone(),
                    name,
                    url,
                    ..Default::default()
                });
            }
        }
        self.save_list();
        cx.notify();
        Ok(id)
    }

    /// Adds a Hangar the app made on a Proxmox, signed in with its first
    /// administrator's token, its certificate pinned; the Proxmox token it
    /// was made with kept beside that token, to upgrade and remove it, and
    /// its host name's certificate's key, should it have one.
    pub fn add_made(
        &mut self,
        name: &str,
        made: &hangar_proxmox::hangar::Made,
        mut proxmox: ProxmoxPlace,
        proxmox_token: &str,
        web: Option<&hangar_proxmox::hangar::Web>,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        let id = store::place_id(&made.url);
        self.tokens.set(&id, &made.token)?;
        self.tokens.set(&proxmox_token_key(&id), proxmox_token)?;
        proxmox.web = match web {
            Some(w) => {
                self.tokens.set(&web_key_key(&id), &w.key)?;
                Some(crate::place::WebPlace {
                    host: w.host.clone(),
                    style: w.style.clone(),
                    cert: w.cert.clone(),
                })
            }
            None => {
                self.tokens.delete(&web_key_key(&id));
                None
            }
        };
        let config = PlaceConfig {
            id: id.clone(),
            name: name.trim().to_string(),
            url: made.url.clone(),
            pin: made.fingerprint.clone(),
            proxmox: Some(proxmox),
        };
        match self.places.iter().position(|(c, _)| c.id == id) {
            Some(i) => {
                self.places[i].0 = config;
                self.connect(i);
            }
            None => self.add_listed(config),
        }
        self.save_list();
        cx.notify();
        Ok(id)
    }

    /// Forgets a place: its token, what was known of it, and its place in
    /// the list.
    pub fn forget(&mut self, id: &str, cx: &mut Context<Self>) {
        let keep: Vec<(String, String)> = self
            .places
            .iter()
            .filter(|(c, _)| c.id != id)
            .map(|(c, _)| (c.id.clone(), c.name.clone()))
            .collect();
        self.arrange(&keep, cx);
    }

    /// Moves a place to the ID it was added again under, as a Hangar given
    /// a host name is reached at it: the place under to takes from's
    /// position in the list and its name, and from is forgotten.
    pub fn moved(&mut self, from: &str, to: &str, cx: &mut Context<Self>) {
        if from == to || self.get(from).is_none() || self.get(to).is_none() {
            return;
        }
        let list: Vec<(String, String)> = self
            .places
            .iter()
            .filter(|(c, _)| c.id != to)
            .map(|(c, _)| {
                if c.id == from {
                    (to.to_string(), c.name.clone())
                } else {
                    (c.id.clone(), String::new())
                }
            })
            .collect();
        for m in &mut self.moves {
            if m.1 == from {
                m.1 = to.to_string();
            }
        }
        self.moves.retain(|(f, t)| f != t && f != from);
        self.moves.push((from.to_string(), to.to_string()));
        self.arrange(&list, cx);
    }

    /// The ID the place once under id was moved to, while a place is
    /// listed under it.
    pub fn moved_to(&self, id: &str) -> Option<String> {
        let (_, to) = self.moves.iter().find(|(f, _)| f == id)?;
        self.get(to).map(|_| to.clone())
    }

    /// The access token the app signs in to a place with.
    pub fn token(&self, id: &str) -> Option<String> {
        self.tokens.get(id)
    }

    /// The Proxmox token a place the app made there was made with.
    pub fn proxmox_token(&self, id: &str) -> Option<String> {
        self.tokens.get(&proxmox_token_key(id))
    }

    /// The host name a Hangar the app made is reached at, with the
    /// certificate and key it serves there, as the app gave them.
    pub fn web(&self, id: &str) -> Option<hangar_proxmox::hangar::Web> {
        let (config, _) = self.get(id)?;
        let w = config.proxmox.as_ref()?.web.clone()?;
        Some(hangar_proxmox::hangar::Web {
            host: w.host,
            style: w.style,
            cert: w.cert,
            key: self.tokens.get(&web_key_key(id))?,
        })
    }

    /// Names a place as the user would have it.
    pub fn rename(&mut self, id: &str, name: &str, cx: &mut Context<Self>) {
        let name = name.trim();
        if let Some((c, _)) = self.places.iter_mut().find(|(c, _)| c.id == id)
            && !name.is_empty()
        {
            c.name = name.to_string();
            self.save_list();
            cx.notify();
        }
    }

    /// Takes the places' list as the Settings window leaves it: each
    /// place's ID and name, in order. A name left empty keeps the one it
    /// had; a place not listed is forgotten, its token and what was known
    /// of it with it. Places added meanwhile keep their place at the end.
    pub fn arrange(&mut self, list: &[(String, String)], cx: &mut Context<Self>) {
        let gone: Vec<String> = self
            .places
            .iter()
            .map(|(c, _)| c.id.clone())
            .filter(|id| !list.iter().any(|(l, _)| l == id))
            .collect();
        for id in &gone {
            self.tokens.delete(id);
            self.tokens.delete(&proxmox_token_key(id));
            self.tokens.delete(&web_key_key(id));
            if let Some(d) = &self.dirs {
                PlaceState::forget(&d.cache, id);
            }
        }
        let mut pairs: Vec<((PlaceConfig, PlaceState), Link)> = std::mem::take(&mut self.places)
            .into_iter()
            .zip(std::mem::take(&mut self.links))
            .filter(|((c, _), _)| !gone.contains(&c.id))
            .collect();
        let mut out = Vec::with_capacity(pairs.len());
        for (id, name) in list {
            if let Some(i) = pairs.iter().position(|((c, _), _)| &c.id == id) {
                let ((mut c, s), l) = pairs.remove(i);
                if !name.trim().is_empty() {
                    c.name = name.trim().to_string();
                }
                out.push(((c, s), l));
            }
        }
        out.extend(pairs);
        (self.places, self.links) = out.into_iter().unzip();
        self.transient.retain(|t| !gone.contains(t));
        self.save_list();
        cx.notify();
    }

    fn save_list(&self) {
        let Some(dirs) = &self.dirs else { return };
        let listed: Vec<PlaceConfig> = self
            .places
            .iter()
            .filter(|(c, _)| !self.transient.contains(&c.id))
            .map(|(c, _)| c.clone())
            .collect();
        let _ = dirs.save_places(&listed);
    }

    /// Opens path among a place's web pages in this computer's browser,
    /// signed in as the app is there: through a link its server makes, else
    /// the page as it is (a server without sign-in links).
    pub fn open_web(places: &Entity<Places>, place: &str, path: &str, cx: &mut App) {
        let ps = places.read(cx);
        let Some((config, _)) = ps.get(place) else {
            return;
        };
        let base = config.url.trim_end_matches('/').to_string();
        let plain = format!("{base}{path}");
        let Some(client) = ps.client(place) else {
            cx.open_url(&plain);
            return;
        };
        let path = path.to_string();
        let task = cx.background_spawn(async move { client.sign_in_link(&path) });
        cx.spawn(async move |cx| {
            let url = match task.await {
                Ok(link) => format!("{base}{link}"),
                Err(_) => plain,
            };
            cx.update(|cx| cx.open_url(&url));
        })
        .detach();
    }

    pub fn client(&self, place: &str) -> Option<Client> {
        let i = self.places.iter().position(|(c, _)| c.id == place)?;
        self.links[i].client.clone()
    }

    /// Carries out a card's action that changes the environment; the event
    /// stream brings the change back.
    pub fn act(&mut self, place: &str, env: &str, action: Action, cx: &mut Context<Self>) {
        let Some(client) = self.client(place) else {
            return;
        };
        let env = env.to_string();
        let task = cx.background_spawn(async move {
            match action {
                Action::Suspend => client.suspend(&env).map(|_| ()),
                Action::Resume | Action::Start => client.start(&env).map(|_| ()),
                Action::Stop => client.stop(&env).map(|_| ()),
                Action::Reset => client.reset(&env).map(|_| ()),
                Action::Delete => client.delete(&env),
                _ => Ok(()),
            }
        });
        self.report(task, cx);
    }

    /// Changes an environment's image -- upgrade, rollback, keep or cancel
    /// -- and takes the environment as it then is.
    pub fn change_image(
        &mut self,
        place: &str,
        env: &str,
        change: &'static str,
        force: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client(place) else {
            return;
        };
        let (place, env) = (place.to_string(), env.to_string());
        let task = cx.background_spawn(async move { client.change_image(&env, change, force) });
        cx.spawn(async move |this, cx| {
            let got = task.await;
            let _ = this.update(cx, |p: &mut Places, cx| match got {
                Ok(e) => p.apply(&place, Update::Environment(Box::new(e)), cx),
                Err(e) => {
                    p.error = Some(e.to_string());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Sets an environment's task, or marks it done for an empty text.
    pub fn set_task(&mut self, place: &str, env: &str, text: &str, cx: &mut Context<Self>) {
        let Some(client) = self.client(place) else {
            return;
        };
        let (env, text) = (env.to_string(), text.trim().to_string());
        let task = cx.background_spawn(async move {
            if text.is_empty() {
                client.end_task(&env)
            } else {
                client.set_task(&env, &text).map(|_| ())
            }
        });
        self.report(task, cx);
    }

    /// Asks for an environment to stop, keeping its disks.
    pub fn stop(&mut self, place: &str, env: &str, cx: &mut Context<Self>) {
        let Some(client) = self.client(place) else {
            return;
        };
        let env = env.to_string();
        let task = cx.background_spawn(async move { client.stop(&env).map(|_| ()) });
        self.report(task, cx);
    }

    /// Says the user has looked at an agent's session.
    pub fn seen(&mut self, place: &str, env: &str, session: &str, cx: &mut Context<Self>) {
        let Some(client) = self.client(place) else {
            return;
        };
        let (env, session) = (env.to_string(), session.to_string());
        let task = cx.background_spawn(async move { client.seen(&env, &session) });
        self.report(task, cx);
    }

    fn report(&mut self, task: Task<Result<(), api::Error>>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            if let Err(e) = task.await {
                let _ = this.update(cx, |p: &mut Places, cx| {
                    p.error = Some(e.to_string());
                    cx.notify();
                });
            }
        })
        .detach();
    }
}

/// Places for a run: the user's own, one given by HANGAR_URL and
/// HANGAR_TOKEN, and any HANGAR_PLACES names (each `name|url|token`,
/// separated by spaces), for this run only.
pub fn from_env(cx: &mut App) -> Entity<Places> {
    let mut transient = vec![];
    let mut given: Vec<(Option<String>, String, String)> = vec![];
    if let (Ok(url), Ok(token)) = (std::env::var("HANGAR_URL"), std::env::var("HANGAR_TOKEN")) {
        given.push((None, url, token));
    }
    for each in std::env::var("HANGAR_PLACES")
        .unwrap_or_default()
        .split_whitespace()
    {
        if let [name, url, token] = each.splitn(3, '|').collect::<Vec<_>>()[..] {
            given.push((Some(name.to_string()), url.to_string(), token.to_string()));
        }
    }
    let mut tokens: Arc<dyn Tokens> = Arc::new(store::Keychain);
    let mem = store::MemoryTokens::default();
    for (name, url, token) in given {
        let Some(url) = store::normalise_url(&url) else {
            continue;
        };
        let id = store::place_id(&url);
        let _ = mem.set(&id, &token);
        transient.push(PlaceConfig {
            name: name.unwrap_or_else(|| id.split(':').next().unwrap_or(&id).to_string()),
            id,
            url,
            ..Default::default()
        });
    }
    if !transient.is_empty() {
        tokens = Arc::new(Layered(Arc::new(mem), tokens));
    }
    let dirs = Dirs::user();
    cx.new(|cx| Places::new(dirs, tokens, transient, cx))
}

/// Where a place's Proxmox token is kept, beside its own.
fn proxmox_token_key(id: &str) -> String {
    format!("{id}#proxmox")
}

fn web_key_key(id: &str) -> String {
    format!("{id}#web")
}

/// Tokens from the first store that has them, set in the second.
struct Layered(Arc<dyn Tokens>, Arc<dyn Tokens>);

impl Tokens for Layered {
    fn get(&self, place: &str) -> Option<String> {
        self.0.get(place).or_else(|| self.1.get(place))
    }
    fn set(&self, place: &str, token: &str) -> Result<(), String> {
        self.1.set(place, token)
    }
    fn delete(&self, place: &str) {
        self.0.delete(place);
        self.1.delete(place);
    }
}
