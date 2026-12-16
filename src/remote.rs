//! Client side: the desktop app connects to an Ablage server on the Linux machine.
//! It keeps a mirror of the server's library and sends changes back.

use crate::engine::{LogLine, Shared};
use crate::model::{Library, Settings};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Saved connection of the desktop app (separate from the server's settings).
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Connection {
    /// "server" or "local"
    pub mode: String,
    pub url: String,
    pub user: String,
    pub token: String,
}

impl Connection {
    fn path() -> PathBuf {
        crate::model::Settings::config_path().with_file_name("verbindung.json")
    }
    pub fn load() -> Connection {
        std::fs::read_to_string(Self::path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }
    pub fn save(&self) {
        let p = Self::path();
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(&p, serde_json::to_string_pretty(self).unwrap_or_default());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
        }
    }
}

pub fn normalize_url(url: &str) -> String {
    let u = url.trim().trim_end_matches('/');
    if u.starts_with("http://") || u.starts_with("https://") {
        u.to_string()
    } else {
        format!("http://{u}")
    }
}

#[derive(Clone)]
pub struct Client {
    pub base: String,
    pub token: String,
    agent: ureq::Agent,
}

fn err_text(e: ureq::Error) -> String {
    match e {
        ureq::Error::Status(401, _) => "Anmeldung abgelaufen – bitte neu verbinden".into(),
        ureq::Error::Status(code, r) => {
            let t = r.into_string().unwrap_or_default();
            let msg = serde_json::from_str::<Value>(&t).ok().and_then(|v| v["error"].as_str().map(|s| s.to_string()));
            format!("Server: {}", msg.unwrap_or_else(|| format!("HTTP {code}")))
        }
        e => format!("Server nicht erreichbar ({e})"),
    }
}

impl Client {
    pub fn new(base: &str, token: &str) -> Client {
        Client {
            base: normalize_url(base),
            token: token.to_string(),
            agent: ureq::AgentBuilder::new()
                .timeout_connect(Duration::from_secs(8))
                .timeout(Duration::from_secs(120))
                .build(),
        }
    }
    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base, path)
    }
    fn auth(&self, r: ureq::Request) -> ureq::Request {
        r.set("Authorization", &format!("Bearer {}", self.token))
    }
    pub fn get(&self, path: &str) -> Result<Value, String> {
        self.auth(self.agent.get(&self.url(path))).call().map_err(err_text)?.into_json().map_err(|e| e.to_string())
    }
    pub fn send(&self, method: &str, path: &str, body: &Value) -> Result<Value, String> {
        self.auth(self.agent.request(method, &self.url(path)))
            .send_json(body.clone())
            .map_err(err_text)?
            .into_json()
            .map_err(|e| e.to_string())
    }
    pub fn bytes(&self, path: &str) -> Result<Vec<u8>, String> {
        let r = self.auth(self.agent.get(&self.url(path))).call().map_err(err_text)?;
        let mut v = vec![];
        std::io::Read::read_to_end(&mut r.into_reader(), &mut v).map_err(|e| e.to_string())?;
        Ok(v)
    }
    pub fn upload(&self, path: &Path) -> Result<Value, String> {
        let data = std::fs::read(path).map_err(|e| e.to_string())?;
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "upload".into());
        let enc: String = name
            .bytes()
            .map(|b| if b.is_ascii_alphanumeric() || b"-_.".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
            .collect();
        self.auth(self.agent.post(&self.url(&format!("/api/upload?name={enc}"))))
            .send_bytes(&data)
            .map_err(err_text)?
            .into_json()
            .map_err(|e| e.to_string())
    }
    /// Downloads a document to a temp folder and returns the local path.
    pub fn download(&self, id: u64, file: &str) -> Result<PathBuf, String> {
        let data = self.bytes(&format!("/api/documents/{id}/file"))?;
        let name = Path::new(file).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| format!("{id}"));
        let dir = std::env::temp_dir().join("ablage-dateien");
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let p = dir.join(format!("{id}_{name}"));
        std::fs::write(&p, data).map_err(|e| e.to_string())?;
        Ok(p)
    }
}

/// Logs in; returns (token, user name, admin).
pub fn login(url: &str, name: &str, password: &str) -> Result<(String, String, bool), String> {
    let c = Client::new(url, "");
    let v = c
        .agent
        .post(&c.url("/api/login"))
        .send_json(json!({"name": name, "password": password}))
        .map_err(|e| match e {
            ureq::Error::Status(401, _) => "Name oder Passwort falsch".to_string(),
            e => err_text(e),
        })?
        .into_json::<Value>()
        .map_err(|e| format!("Das ist kein Ablage-Server ({e})"))?;
    let token = v["token"].as_str().ok_or("Das ist kein Ablage-Server")?.to_string();
    Ok((token, v["user"].as_str().unwrap_or("").to_string(), v["admin"].as_bool().unwrap_or(false)))
}

pub enum Op {
    PutDoc(u64, Value),
    Delete(u64),
    Process(u64),
    Upload(PathBuf),
    PutMeta(Value),
    PutSettings(Value),
    AddUser(String, String, bool),
    DelUser(String),
    PutUser(String, Value),
    PutFamilyDefaults(Value),
    MailFetch,
}

pub struct Remote {
    pub client: Client,
    pub url: String,
    pub user: String,
    pub admin: bool,
    /// Last state received from (or sent to) the server.
    pub snapshot: Library,
    pub ops: VecDeque<Op>,
    pub version: u64,
    pub online: bool,
    pub status: String,
    pub my_token: String,
    /// Names of all family members (for sharing).
    pub family: Vec<String>,
    pub used_bytes: u64,
    pub quota_bytes: u64,
    pub reader: bool,
    pub settings_loaded: bool,
    pub stop: Arc<AtomicBool>,
}

impl Remote {
    pub fn new(conn: &Connection, admin: bool) -> Remote {
        Remote {
            client: Client::new(&conn.url, &conn.token),
            url: normalize_url(&conn.url),
            user: conn.user.clone(),
            admin,
            snapshot: Library::default(),
            ops: VecDeque::new(),
            version: 0,
            online: false,
            status: "Verbinde …".into(),
            my_token: String::new(),
            family: vec![],
            used_bytes: 0,
            quota_bytes: 0,
            reader: false,
            settings_loaded: false,
            stop: Arc::new(AtomicBool::new(false)),
        }
    }
}

fn doc_fields(d: &crate::model::Document) -> Value {
    json!({"title": d.title, "created": d.created, "correspondent": d.correspondent,
        "document_type": d.doc_type, "tags": d.tags, "notes": d.notes, "private": d.private, "shared_with": d.shared_with})
}

/// What changed between the last server state and the edited library.
pub fn diff_ops(old: &Library, new: &Library) -> Vec<Op> {
    let mut ops = vec![];
    let meta = |l: &Library| json!({"tags": l.tags, "correspondents": l.correspondents, "doc_types": l.doc_types, "rules": l.rules});
    let (mo, mn) = (meta(old), meta(new));
    if mo != mn {
        ops.push(Op::PutMeta(mn));
    }
    for d in &new.documents {
        let changed = match old.doc(d.id) {
            Some(o) => doc_fields(o) != doc_fields(d),
            None => false,
        };
        if changed {
            ops.push(Op::PutDoc(d.id, doc_fields(d)));
        }
    }
    ops
}

fn run_op(c: &Client, op: Op) -> Result<Option<String>, String> {
    match op {
        Op::PutDoc(id, v) => c.send("PUT", &format!("/api/documents/{id}"), &v).map(|_| None),
        Op::Delete(id) => c.send("DELETE", &format!("/api/documents/{id}"), &json!({})).map(|_| None),
        Op::Process(id) => c.send("POST", &format!("/api/documents/{id}/process"), &json!({})).map(|_| None),
        Op::Upload(p) => {
            let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            c.upload(&p).map(|v| {
                Some(match v["imported"].as_u64() {
                    Some(n) => format!(
                        "ZIP {name}: {n} Dokument(e) aufgenommen, {} unverändert, {} übersprungen",
                        v["unchanged"].as_array().map(|a| a.len()).unwrap_or(0),
                        v["skipped"].as_array().map(|a| a.len()).unwrap_or(0)
                    ),
                    None => format!("Hochgeladen: {name}"),
                })
            })
        }
        Op::PutMeta(v) => c.send("PUT", "/api/library-meta", &v).map(|_| None),
        Op::PutSettings(v) => c.send("PUT", "/api/settings", &v).map(|_| Some("Einstellungen auf dem Server gespeichert".into())),
        Op::AddUser(n, p, a) => c
            .send("POST", "/api/users", &json!({"name": n, "password": p, "admin": a}))
            .map(|_| Some(format!("Benutzer {n} angelegt"))),
        Op::DelUser(n) => {
            let enc: String = n.bytes().map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
            c.send("DELETE", &format!("/api/users/{enc}"), &json!({})).map(|_| Some(format!("Benutzer {n} entfernt")))
        }
        Op::PutUser(n, v) => {
            let enc: String = n.bytes().map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
            c.send("PUT", &format!("/api/users/{enc}"), &v).map(|_| Some(format!("{n} geändert")))
        }
        Op::PutFamilyDefaults(v) => c.send("PUT", "/api/family-defaults", &v).map(|_| Some("Familien-Vorgaben gespeichert".into())),
        Op::MailFetch => c.send("POST", "/api/mail/fetch", &json!({})).map(|_| Some("E-Mail-Abruf auf dem Server gestartet".into())),
    }
}

/// Keeps the mirror in sync: sends queued changes, fetches news every few seconds.
pub fn start_sync(shared: Shared) {
    let stop = shared.lock().unwrap().remote.as_ref().map(|r| r.stop.clone()).unwrap_or_default();
    std::thread::spawn(move || {
        let mut last_fetch = Instant::now() - Duration::from_secs(60);
        loop {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(Duration::from_millis(250));
            let (client, ops, version, need_settings, admin, need_token) = {
                let mut core = shared.lock().unwrap();
                let Some(r) = core.remote.as_mut() else { return };
                let ops: Vec<Op> = r.ops.drain(..).collect();
                (r.client.clone(), ops, r.version, !r.settings_loaded, r.admin, r.my_token.is_empty())
            };
            let had_ops = !ops.is_empty();
            let mut settings_changed = false;
            for op in ops {
                if matches!(op, Op::PutSettings(_) | Op::AddUser(..) | Op::DelUser(_) | Op::PutUser(..) | Op::PutFamilyDefaults(_)) {
                    settings_changed = true;
                }
                let r = run_op(&client, op);
                let mut core = shared.lock().unwrap();
                match r {
                    Ok(Some(msg)) => core.log(msg, false),
                    Ok(None) => {}
                    Err(e) => core.log(e, true),
                }
            }
            if !had_ops && last_fetch.elapsed() < Duration::from_secs(3) {
                continue;
            }
            last_fetch = Instant::now();
            let since = if had_ops { 0 } else { version };
            let res = client.get(&format!("/api/library?since={since}"));
            let settings = if admin && (need_settings || settings_changed) { client.get("/api/settings").ok() } else { None };
            let token = if need_token { client.get("/api/my-token").ok() } else { None };
            let changed = res.as_ref().map(|v| !v["unchanged"].as_bool().unwrap_or(false)).unwrap_or(false);
            let me = if need_token || changed || had_ops { client.get("/api/me").ok() } else { None };
            let mut core = shared.lock().unwrap();
            let editing = core.editing;
            let mut new_lib = None;
            {
                let Some(r) = core.remote.as_mut() else { return };
                match &res {
                    Ok(v) => {
                        r.online = true;
                        r.status = "verbunden".into();
                        r.admin = v["admin"].as_bool().unwrap_or(r.admin);
                        if let Some(t) = token.as_ref().and_then(|t| t["token"].as_str()) {
                            r.my_token = t.to_string();
                        }
                        if let Some(m) = &me {
                            r.family = m["family"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
                            r.used_bytes = m["used_bytes"].as_u64().unwrap_or(0);
                            r.quota_bytes = m["quota_bytes"].as_u64().unwrap_or(0);
                            r.reader = m["reader"].as_bool().unwrap_or(false);
                        }
                        if !v["unchanged"].as_bool().unwrap_or(false) && !editing && r.ops.is_empty() {
                            if let Ok(lib) = serde_json::from_value::<Library>(v["library"].clone()) {
                                r.snapshot = lib.clone();
                                r.version = v["version"].as_u64().unwrap_or(0);
                                new_lib = Some(lib);
                            }
                        }
                    }
                    Err(e) => {
                        r.online = false;
                        r.status = e.clone();
                    }
                }
                if settings.as_ref().map(|s| serde_json::from_value::<Settings>(s.clone()).is_ok()).unwrap_or(false) {
                    r.settings_loaded = true;
                }
            }
            if let Some(s) = settings.and_then(|s| serde_json::from_value::<Settings>(s).ok()) {
                core.settings = s;
            }
            if let Some(lib) = new_lib {
                core.lib = lib;
            }
            if let Ok(v) = &res {
                core.busy = v["busy"]["id"].as_u64().map(|id| (id, v["busy"]["stage"].as_str().unwrap_or("").to_string()));
                if let Some(arr) = v["log"].as_array() {
                    core.log = arr
                        .iter()
                        .map(|l| LogLine {
                            time: l["time"].as_str().unwrap_or("").into(),
                            text: l["text"].as_str().unwrap_or("").into(),
                            error: l["error"].as_bool().unwrap_or(false),
                        })
                        .collect();
                }
            }
            core.poke();
        }
    });
}
