//! Web server: browser interface for the family, JSON API and MCP over HTTP.

use crate::engine::{ensure_thumb, Shared};
use crate::model::{search_score, snippet, Status, User};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Read;
use std::sync::{Arc, Mutex};
use tiny_http::{Header, Method, Request, Response, Server};

const INDEX: &str = include_str!("web/index.html");

pub struct Running {
    server: Arc<Server>,
    threads: usize,
    pub addr: String,
}

impl Running {
    pub fn stop(self) {
        for _ in 0..self.threads {
            self.server.unblock();
        }
    }
}

#[derive(Clone)]
struct Auth {
    user: Option<String>,
    admin: bool,
    /// may only look, not change anything
    reader: bool,
}

type Sessions = Arc<Mutex<HashMap<String, String>>>;

pub fn start(shared: Shared) -> Result<Running, String> {
    let addr = shared.lock().unwrap().settings.server_addr.clone();
    let server = Arc::new(Server::http(&addr).map_err(|e| format!("Server konnte nicht starten ({addr}): {e}"))?);
    let sessions: Sessions = Arc::new(Mutex::new(load_sessions(&shared)));
    let threads = 6;
    for _ in 0..threads {
        let server = server.clone();
        let shared = shared.clone();
        let sessions = sessions.clone();
        std::thread::spawn(move || {
            while let Ok(req) = server.recv() {
                handle(&shared, &sessions, req);
            }
        });
    }
    shared.lock().unwrap().log(format!("Web-Server läuft auf http://{addr}"), false);
    Ok(Running { server, threads, addr })
}

fn sessions_path(shared: &Shared) -> std::path::PathBuf {
    shared.lock().unwrap().storage().join(".sitzungen.json")
}

fn load_sessions(shared: &Shared) -> HashMap<String, String> {
    std::fs::read_to_string(sessions_path(shared)).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

fn save_sessions(shared: &Shared, s: &HashMap<String, String>) {
    let _ = std::fs::write(sessions_path(shared), serde_json::to_string(s).unwrap_or_default());
}

fn header(name: &str, value: &str) -> Header {
    Header::from_bytes(name.as_bytes(), value.as_bytes()).unwrap()
}

fn cors(mut r: Response<std::io::Cursor<Vec<u8>>>) -> Response<std::io::Cursor<Vec<u8>>> {
    r.add_header(header("Access-Control-Allow-Origin", "*"));
    r.add_header(header("Access-Control-Allow-Headers", "Authorization, Content-Type, Mcp-Session-Id, Mcp-Protocol-Version"));
    r.add_header(header("Access-Control-Allow-Methods", "GET, POST, PUT, DELETE, OPTIONS"));
    r
}

fn reply_json(req: Request, code: u16, v: Value) {
    let r = Response::from_string(v.to_string())
        .with_status_code(code)
        .with_header(header("Content-Type", "application/json; charset=utf-8"));
    let _ = req.respond(cors(r));
}

fn reply_err(req: Request, code: u16, msg: &str) {
    reply_json(req, code, json!({"error": msg}));
}

fn reply_bytes(req: Request, ctype: &str, data: Vec<u8>, extra: Option<(&str, String)>) {
    let mut r = Response::from_data(data).with_header(header("Content-Type", ctype));
    if let Some((k, v)) = extra {
        r.add_header(header(k, &v));
    }
    let _ = req.respond(cors(r));
}

fn redirect(req: Request, url: &str) {
    let r = Response::from_data(vec![]).with_status_code(302).with_header(header("Location", url)).with_header(header("Cache-Control", "no-store"));
    let _ = req.respond(r);
}

fn sso_error(req: Request, msg: &str) {
    let html = crate::sso::page(
        "Anmeldung fehlgeschlagen",
        &format!("<h1>Anmeldung fehlgeschlagen</h1><p>{}</p><a href=\"/\">Zurück zur Anmeldung</a>", crate::sso::html_escape(msg)),
    );
    let r = Response::from_data(html.into_bytes()).with_status_code(400).with_header(header("Content-Type", "text/html; charset=utf-8"));
    let _ = req.respond(r);
}

/// "https://host" as the browser sees it (honours a reverse proxy's X-Forwarded-* headers).
fn request_base(req: &Request) -> String {
    let mut host = String::new();
    let mut proto = "http".to_string();
    let mut fwd_host = String::new();
    for h in req.headers() {
        if h.field.equiv("Host") {
            host = h.value.as_str().to_string();
        } else if h.field.equiv("X-Forwarded-Proto") {
            proto = h.value.as_str().split(',').next().unwrap_or("http").trim().to_string();
        } else if h.field.equiv("X-Forwarded-Host") {
            fwd_host = h.value.as_str().split(',').next().unwrap_or("").trim().to_string();
        }
    }
    if !fwd_host.is_empty() {
        host = fwd_host;
    }
    format!("{proto}://{host}")
}

/// Finds or creates the family account for an SSO identity. Administrators stay local accounts.
fn sso_account(shared: &Shared, id: &crate::sso::Identity) -> Result<String, String> {
    let mut core = shared.lock().unwrap();
    if core.settings.users.is_empty() {
        return Err("Bitte zuerst ein lokales Verwalterkonto anlegen – erst danach können sich andere per SSO anmelden.".into());
    }
    let group = core.settings.sso_admin_group.trim().to_string();
    let in_admin_group = !group.is_empty() && id.groups.iter().any(|g| g.eq_ignore_ascii_case(&group));
    let admins = core.settings.users.iter().filter(|u| u.admin).count();
    let (name, created) = if let Some(u) = core.settings.users.iter_mut().find(|u| u.sso_sub == id.sub) {
        u.apply_identity(id);
        if !group.is_empty() && u.admin != in_admin_group && (in_admin_group || admins > 1) {
            u.admin = in_admin_group;
            if u.admin {
                u.reader = false;
            }
        }
        (u.name.clone(), false)
    } else {
        if !core.settings.sso_auto_create {
            return Err(format!(
                "Für „{}“ gibt es noch kein Konto bei Papyrix. Bitte den Verwalter fragen, die automatische Kontoanlage einzuschalten.",
                id.name
            ));
        }
        // an existing local family member with the same name (not an administrator) is linked, so their documents stay theirs
        if let Some(u) = core
            .settings
            .users
            .iter_mut()
            .find(|u| u.sso_sub.is_empty() && !u.admin && u.name.eq_ignore_ascii_case(&id.name))
        {
            u.sso_sub = id.sub.clone();
            u.apply_identity(id);
            (u.name.clone(), false)
        } else {
            let mut name = id.name.chars().filter(|c| !c.is_control()).collect::<String>().trim().to_string();
            if core.settings.users.iter().any(|u| u.name.eq_ignore_ascii_case(&name)) {
                let base = name.clone();
                let mut n = 2;
                while core.settings.users.iter().any(|u| u.name.eq_ignore_ascii_case(&name)) {
                    name = format!("{base} {n}");
                    n += 1;
                }
            }
            let mut user = User {
                name: name.clone(),
                admin: in_admin_group,
                api_token: crate::model::random_token(24),
                sso_sub: id.sub.clone(),
                ..Default::default()
            };
            user.apply_identity(id);
            core.settings.users.push(user);
            (name, true)
        }
    };
    let _ = core.settings.save();
    core.log(
        if created { format!("{name} hat sich zum ersten Mal per SSO angemeldet – Konto angelegt") } else { format!("{name} hat sich per SSO angemeldet") },
        false,
    );
    Ok(name)
}

pub fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => {
                match std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    Some(v) => {
                        out.push(v);
                        i += 2;
                    }
                    None => out.push(b'%'),
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn parse_query(q: &str) -> HashMap<String, String> {
    q.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let mut it = p.splitn(2, '=');
            (decode(it.next().unwrap_or("")), decode(it.next().unwrap_or("")))
        })
        .collect()
}

fn authorize(shared: &Shared, sessions: &Sessions, token: &str) -> Option<Auth> {
    let core = shared.lock().unwrap();
    let s = &core.settings;
    if s.users.is_empty() && s.server_token.is_empty() {
        return Some(Auth { user: None, admin: true, reader: false });
    }
    if token.is_empty() {
        return None;
    }
    // The server token only works while nobody has an account: once family members exist,
    // even administrators see only their own and shared documents.
    if s.users.is_empty() && !s.server_token.is_empty() && token == s.server_token {
        return Some(Auth { user: None, admin: true, reader: false });
    }
    let name = sessions.lock().unwrap().get(token).cloned();
    let user = match name {
        Some(n) => s.users.iter().find(|u| u.name == n),
        None => s.users.iter().find(|u| !u.api_token.is_empty() && u.api_token == token),
    }?;
    Some(Auth { user: Some(user.name.clone()), admin: user.admin, reader: user.reader && !user.admin })
}

fn body_json(req: &mut Request) -> Value {
    let mut s = String::new();
    let _ = req.as_reader().take(5_000_000).read_to_string(&mut s);
    serde_json::from_str(&s).unwrap_or(Value::Null)
}

fn handle(shared: &Shared, sessions: &Sessions, mut req: Request) {
    let url = req.url().to_string();
    let (path, query) = url.split_once('?').unwrap_or((&url, ""));
    let path = path.trim_end_matches('/').to_string();
    let q = parse_query(query);
    let method = req.method().clone();

    if method == Method::Options {
        let _ = req.respond(cors(Response::from_data(vec![]).with_status_code(204)));
        return;
    }
    if method == Method::Get && (path.is_empty() || path == "/index.html") {
        reply_bytes(req, "text/html; charset=utf-8", INDEX.as_bytes().to_vec(), Some(("Cache-Control", "no-cache".into())));
        return;
    }
    // installable app (PWA)
    if method == Method::Get {
        match path.as_str() {
            "/manifest.webmanifest" => {
                return reply_bytes(req, "application/manifest+json", crate::pwa::MANIFEST.as_bytes().to_vec(), None);
            }
            "/sw.js" => {
                return reply_bytes(req, "text/javascript; charset=utf-8", crate::pwa::SERVICE_WORKER.as_bytes().to_vec(), Some(("Cache-Control", "no-cache".into())));
            }
            p if p.ends_with(".png") => {
                if let Some(data) = crate::pwa::icon(p.trim_start_matches('/')) {
                    return reply_bytes(req, "image/png", data, Some(("Cache-Control", "max-age=86400".into())));
                }
            }
            _ => {}
        }
    }
    // shared files arrive here only when the service worker isn't active yet
    if method == Method::Post && path == "/share-target" {
        return redirect(req, "/");
    }

    let mut token = q.get("token").cloned().unwrap_or_default();
    for h in req.headers() {
        if h.field.equiv("Authorization") {
            token = h.value.as_str().trim_start_matches("Bearer ").trim().to_string();
        }
    }

    if path == "/api/login" && method == Method::Post {
        let b = body_json(&mut req);
        let name = b["name"].as_str().unwrap_or("").trim().to_string();
        let pass = b["password"].as_str().unwrap_or("").to_string();
        let found = {
            let core = shared.lock().unwrap();
            let s = &core.settings;
            if s.users.is_empty() {
                if s.server_token.is_empty() {
                    // no protection configured: everyone is admin
                    Some(("offen".to_string(), String::new(), true))
                } else if pass == s.server_token {
                    Some((s.server_token.clone(), String::new(), true))
                } else {
                    None
                }
            } else {
                let u = s.users.iter().find(|u| u.name.eq_ignore_ascii_case(&name));
                match u {
                    // the personal key also works (e.g. for SSO accounts in the desktop app)
                    Some(u) if !u.api_token.is_empty() && pass == u.api_token => Some((String::new(), u.name.clone(), u.admin)),
                    Some(u) if u.check(&pass) => {
                        if s.sso_enabled && s.sso_local_admins_only && !u.admin {
                            drop(core);
                            return reply_err(req, 403, "Bitte über SSO anmelden – die Passwort-Anmeldung ist nur noch für Verwalter.");
                        }
                        Some((String::new(), u.name.clone(), u.admin))
                    }
                    _ => None,
                }
            }
        };
        match found {
            Some((tok, user, admin)) => {
                let tok = if tok.is_empty() {
                    let t = crate::model::random_token(24);
                    let mut s = sessions.lock().unwrap();
                    s.insert(t.clone(), user.clone());
                    save_sessions(shared, &s);
                    t
                } else {
                    tok
                };
                reply_json(req, 200, json!({"token": tok, "user": user, "admin": admin}));
            }
            None => reply_err(req, 401, "Name oder Passwort falsch"),
        }
        return;
    }

    // ---- single sign-on (public endpoints) ----
    if path.starts_with("/api/sso/") && method == Method::Get {
        let settings = shared.lock().unwrap().settings.clone();
        let base = request_base(&req);
        match path.as_str() {
            "/api/sso/info" => {
                let on = settings.sso_enabled && !settings.sso_client_id.trim().is_empty() && !settings.sso_issuer.trim().is_empty();
                let label = if settings.sso_label.trim().is_empty() { "Mit SSO anmelden".to_string() } else { settings.sso_label.clone() };
                return reply_json(req, 200, json!({"enabled": on, "label": label, "local_admins_only": settings.sso_local_admins_only}));
            }
            "/api/sso/start" => {
                return match crate::sso::start(&settings, &base) {
                    Ok(url) => redirect(req, &url),
                    Err(e) => sso_error(req, &e),
                };
            }
            "/api/sso/callback" => {
                if let Some(err) = q.get("error") {
                    let desc = q.get("error_description").cloned().unwrap_or_default();
                    return sso_error(req, &format!("Der Anbieter meldet: {err} {desc}"));
                }
                let (code, state) = (q.get("code").cloned().unwrap_or_default(), q.get("state").cloned().unwrap_or_default());
                let ident = match crate::sso::finish(&settings, &code, &state) {
                    Ok(i) => i,
                    Err(e) => return sso_error(req, &e),
                };
                let name = match sso_account(shared, &ident) {
                    Ok(n) => n,
                    Err(e) => return sso_error(req, &e),
                };
                let t = crate::model::random_token(24);
                {
                    let mut s = sessions.lock().unwrap();
                    s.insert(t.clone(), name);
                    save_sessions(shared, &s);
                }
                let html = crate::sso::page(
                    "Angemeldet",
                    &format!("<h1>Angemeldet</h1><p>Einen Moment …</p><script>localStorage.setItem('ablage_token','{t}');location.replace('/')</script>"),
                );
                return reply_bytes(req, "text/html; charset=utf-8", html.into_bytes(), Some(("Cache-Control", "no-store".into())));
            }
            _ => {}
        }
    }

    let Some(auth) = authorize(shared, sessions, &token) else {
        let multi = !shared.lock().unwrap().settings.users.is_empty();
        reply_json(req, 401, json!({"error": "Anmeldung erforderlich", "login": if multi {"users"} else {"token"}}));
        return;
    };
    let user = auth.user.clone();
    let caller = |via: &str| crate::mcp::Caller { user: user.clone(), admin: auth.admin, read_only: auth.reader, via: via.into() };

    if path == "/api/chat" && method == Method::Post {
        let b = body_json(&mut req);
        let c = caller("Assistent");
        let shared2 = shared.clone();
        return match crate::chat::run(&shared2, &c, &b["messages"]) {
            Ok(v) => reply_json(req, 200, v),
            Err(e) => reply_json(req, 200, json!({"error": e})),
        };
    }

    if path == "/mcp" {
        match method {
            Method::Post => {
                let msg = body_json(&mut req);
                let c = caller("MCP");
                let reply = match &msg {
                    Value::Array(b) => {
                        let r: Vec<Value> = b.iter().filter_map(|m| crate::mcp::handle(shared, m, &c)).collect();
                        if r.is_empty() { None } else { Some(Value::Array(r)) }
                    }
                    m => crate::mcp::handle(shared, m, &c),
                };
                match reply {
                    Some(r) => reply_json(req, 200, r),
                    None => {
                        let _ = req.respond(cors(Response::from_data(vec![]).with_status_code(202)));
                    }
                }
            }
            _ => reply_err(req, 405, "Nur POST"),
        }
        return;
    }

    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    if auth.reader
        && method != Method::Get
        && !matches!(parts.as_slice(), ["api", "logout"] | ["api", "me", "password"] | ["api", "me", "notify"] | ["api", "me", "notify", "test"])
    {
        return reply_err(req, 403, "Du hast nur Lesezugriff");
    }
    match (method.clone(), parts.as_slice()) {
        (Method::Get, ["api", "me"]) => {
            let core = shared.lock().unwrap();
            let s = &core.settings;
            let multi = !s.users.is_empty();
            let (used, quota) = match &user {
                Some(n) => (
                    core.lib.used_bytes(n),
                    s.users.iter().find(|u| &u.name == n).map(|u| u.quota_bytes(s.default_quota_mb)).unwrap_or(0),
                ),
                None => (0, 0),
            };
            let family: Vec<String> = s.users.iter().map(|u| u.name.clone()).collect();
            let me = user.as_ref().and_then(|n| s.users.iter().find(|u| &u.name == n));
            let sso = me.map(|u| !u.sso_sub.is_empty()).unwrap_or(false);
            let notify_url = me.map(|u| u.notify_url.clone()).unwrap_or_default();
            let remind_days = me.map(|u| if u.remind_days == 0 { 7 } else { u.remind_days }).unwrap_or(7);
            let profile = me.map(|u| json!({"shown_name": u.shown_name(), "given_name": u.given_name, "family_name": u.family_name,
                "display_name": u.display_name, "email": u.email, "picture": u.picture, "groups": u.groups, "details": u.profile}));
            let v = json!({"user": user, "profile": profile, "admin": auth.admin, "reader": auth.reader, "multi_user": multi, "sso": sso,
                "notify_url": notify_url, "remind_days": remind_days,
                "used_bytes": used, "quota_bytes": quota, "family": family, "default_private": s.default_private});
            drop(core);
            reply_json(req, 200, v);
        }
        (Method::Put, ["api", "me", "password"]) => {
            let b = body_json(&mut req);
            let (old, new) = (b["old"].as_str().unwrap_or(""), b["new"].as_str().unwrap_or(""));
            let Some(me) = user.clone() else { return reply_err(req, 400, "Ohne Benutzerkonto angemeldet") };
            if new.len() < 6 {
                return reply_err(req, 400, "Das neue Passwort braucht mindestens 6 Zeichen");
            }
            let mut core = shared.lock().unwrap();
            let ok = match core.settings.users.iter_mut().find(|u| u.name == me) {
                Some(u) if u.check(old) => {
                    u.set_password(new);
                    true
                }
                _ => false,
            };
            if ok {
                let _ = core.settings.save();
            }
            drop(core);
            if ok { reply_json(req, 200, json!({"ok": true})) } else { reply_err(req, 403, "Altes Passwort stimmt nicht") }
        }
        (Method::Post, ["api", "logout"]) => {
            let mut s = sessions.lock().unwrap();
            s.remove(&token);
            save_sessions(shared, &s);
            drop(s);
            reply_json(req, 200, json!({"ok": true}));
        }
        (Method::Get, ["api", "documents"]) => {
            let mut core = shared.lock().unwrap();
            core.reload_if_changed();
            let text = q.get("q").cloned().unwrap_or_default();
            let tag = q.get("tag").cloned().unwrap_or_default();
            let corr = q.get("correspondent").cloned().unwrap_or_default();
            let typ = q.get("type").cloned().unwrap_or_default();
            let only = q.get("status").cloned().unwrap_or_default();
            let mut hits: Vec<_> = core
                .lib
                .documents
                .iter()
                .filter(|d| d.visible_to(user.as_deref()))
                .filter(|d| tag.is_empty() || d.tags.contains(&tag))
                .filter(|d| corr.is_empty() || d.correspondent == corr)
                .filter(|d| typ.is_empty() || d.doc_type == typ)
                .filter(|d| match only.as_str() {
                    "inbox" => !matches!(d.status, Status::Done),
                    "untagged" => d.tags.is_empty(),
                    "dupes" => d.similar.iter().any(|s| core.lib.doc(*s).map(|o| o.visible_to(user.as_deref())).unwrap_or(false)),
                    _ => true,
                })
                .filter_map(|d| search_score(d, &text).map(|s| (s, d)))
                .collect();
            if text.trim().is_empty() {
                hits.sort_by(|a, b| b.1.created.cmp(&a.1.created).then(b.1.id.cmp(&a.1.id)));
            } else {
                hits.sort_by(|a, b| b.0.cmp(&a.0));
            }
            let list: Vec<Value> = hits.iter().take(500).map(|(_, d)| with_rights(doc_json(d, &text, false), d, &auth)).collect();
            reply_json(req, 200, json!({"total": hits.len(), "documents": list}));
        }
        // ---- trash ----
        (Method::Get, ["api", "trash"]) => {
            let core = shared.lock().unwrap();
            let now = chrono::Local::now().naive_local();
            let list: Vec<Value> = core
                .lib
                .trash
                .iter()
                .rev()
                .filter(|d| d.visible_to(user.as_deref()))
                .map(|d| {
                    let left = chrono::NaiveDateTime::parse_from_str(&d.deleted, "%Y-%m-%d %H:%M")
                        .map(|t| crate::model::TRASH_DAYS - (now - t).num_days())
                        .unwrap_or(crate::model::TRASH_DAYS)
                        .max(0);
                    let mut v = with_rights(doc_json(d, "", false), d, &auth);
                    v["deleted"] = json!(d.deleted);
                    v["days_left"] = json!(left);
                    v
                })
                .collect();
            drop(core);
            reply_json(req, 200, json!({"documents": list, "days": crate::model::TRASH_DAYS}));
        }
        (Method::Post, ["api", "trash", id, "restore"]) => {
            let id: u64 = id.parse().unwrap_or(0);
            let mut core = shared.lock().unwrap();
            core.reload_if_changed();
            let ok = core.lib.trash.iter().find(|d| d.id == id).map(|d| d.manageable_by(user.as_deref(), auth.admin)).unwrap_or(false);
            if !ok {
                drop(core);
                return reply_err(req, 404, "Nicht im Papierkorb oder nicht deins");
            }
            let r = core.restore(id);
            drop(core);
            match r {
                Ok(t) => reply_json(req, 200, json!({"ok": true, "title": t})),
                Err(e) => reply_err(req, 400, &e),
            }
        }
        (Method::Delete, ["api", "trash", id]) => {
            let id: u64 = id.parse().unwrap_or(0);
            let mut core = shared.lock().unwrap();
            core.reload_if_changed();
            let ok = core.lib.trash.iter().find(|d| d.id == id).map(|d| d.manageable_by(user.as_deref(), auth.admin)).unwrap_or(false);
            if ok {
                core.purge(id);
            }
            drop(core);
            reply_json(req, if ok { 200 } else { 404 }, json!({"ok": ok}));
        }
        (Method::Delete, ["api", "trash"]) => {
            let mut core = shared.lock().unwrap();
            core.reload_if_changed();
            let mine: Vec<u64> = core.lib.trash.iter().filter(|d| d.manageable_by(user.as_deref(), auth.admin)).map(|d| d.id).collect();
            for id in &mine {
                core.purge(*id);
            }
            drop(core);
            reply_json(req, 200, json!({"ok": true, "removed": mine.len()}));
        }
        // ---- due dates ----
        (Method::Get, ["api", "deadlines"]) => {
            let days: i64 = q.get("days").and_then(|s| s.parse().ok()).unwrap_or(3650);
            let all = q.contains_key("all");
            let today = chrono::Local::now().date_naive();
            let core = shared.lock().unwrap();
            let mut list: Vec<Value> = vec![];
            for d in core.lib.documents.iter().filter(|d| d.visible_to(user.as_deref())) {
                for (i, f) in d.deadlines.iter().enumerate() {
                    if f.done && !all {
                        continue;
                    }
                    let Ok(date) = chrono::NaiveDate::parse_from_str(&f.date, "%Y-%m-%d") else { continue };
                    let left = (date - today).num_days();
                    if left > days || (!all && left < -60) {
                        continue;
                    }
                    list.push(json!({"doc": d.id, "title": d.title, "correspondent": d.correspondent, "index": i,
                        "date": f.date, "kind": f.kind, "text": f.text, "done": f.done, "days_left": left}));
                }
            }
            drop(core);
            list.sort_by(|a, b| a["date"].as_str().cmp(&b["date"].as_str()));
            reply_json(req, 200, json!({"deadlines": list}));
        }
        (Method::Put, ["api", "documents", id, "deadlines", idx]) => {
            let b = body_json(&mut req);
            let (id, idx): (u64, usize) = (id.parse().unwrap_or(0), idx.parse().unwrap_or(usize::MAX));
            let mut core = shared.lock().unwrap();
            core.reload_if_changed();
            let ok = match core.lib.doc_mut(id).filter(|d| d.visible_to(user.as_deref())).and_then(|d| d.deadlines.get_mut(idx)) {
                Some(f) => {
                    if let Some(x) = b["done"].as_bool() {
                        f.done = x;
                    }
                    true
                }
                None => false,
            };
            if ok {
                core.save();
            }
            drop(core);
            reply_json(req, if ok { 200 } else { 404 }, json!({"ok": ok}));
        }
        // ---- versions and duplicates ----
        (Method::Post, ["api", "documents", id, "merge-into", target]) => {
            let (id, target): (u64, u64) = (id.parse().unwrap_or(0), target.parse().unwrap_or(0));
            let mut core = shared.lock().unwrap();
            core.reload_if_changed();
            let me = user.as_deref();
            let ok = |d: Option<&crate::model::Document>| d.map(|d| d.visible_to(me) && d.manageable_by(me, auth.admin)).unwrap_or(false);
            if id == target || !ok(core.lib.doc(id)) || !ok(core.lib.doc(target)) {
                drop(core);
                return reply_err(req, 403, "Zusammenführen geht nur mit Dokumenten, die du selbst hochgeladen hast.");
            }
            let r = core.merge_version(id, target);
            drop(core);
            match r {
                Ok(()) => reply_json(req, 200, json!({"ok": true, "id": target})),
                Err(e) => reply_err(req, 400, &e),
            }
        }
        (Method::Post, ["api", "documents", id, "split"]) => {
            let id: u64 = id.parse().unwrap_or(0);
            let mut core = shared.lock().unwrap();
            core.reload_if_changed();
            let ok = core.lib.doc(id).map(|d| d.visible_to(user.as_deref()) && d.manageable_by(user.as_deref(), auth.admin)).unwrap_or(false);
            if !ok {
                drop(core);
                return reply_err(req, 403, "Nur wer das Dokument hochgeladen hat, kann es trennen.");
            }
            let r = core.split_version(id);
            drop(core);
            match r {
                Ok(new_id) => reply_json(req, 200, json!({"ok": true, "id": new_id})),
                Err(e) => reply_err(req, 400, &e),
            }
        }
        (Method::Post, ["api", "documents", id, "versions", n, "restore"]) => {
            let (id, n): (u64, usize) = (id.parse().unwrap_or(0), n.parse().unwrap_or(usize::MAX));
            let mut core = shared.lock().unwrap();
            core.reload_if_changed();
            let ok = core.lib.doc(id).map(|d| d.visible_to(user.as_deref()) && d.manageable_by(user.as_deref(), auth.admin)).unwrap_or(false);
            if !ok {
                drop(core);
                return reply_err(req, 403, "Nur wer das Dokument hochgeladen hat, kann Versionen wiederherstellen.");
            }
            let r = core.restore_version(id, n);
            drop(core);
            match r {
                Ok(()) => reply_json(req, 200, json!({"ok": true})),
                Err(e) => reply_err(req, 400, &e),
            }
        }
        (Method::Get, ["api", "documents", id, "versions", n, "file"]) => {
            let (id, n): (u64, usize) = (id.parse().unwrap_or(0), n.parse().unwrap_or(usize::MAX));
            let (v, storage) = {
                let core = shared.lock().unwrap();
                (core.lib.doc(id).filter(|d| d.visible_to(user.as_deref())).and_then(|d| d.versions.get(n).cloned()), core.storage())
            };
            let Some(v) = v else { return reply_err(req, 404, "Nicht gefunden") };
            match std::fs::read(storage.join(&v.file)) {
                Ok(data) => {
                    let ascii: String = v.original_name.chars().map(|c| if c.is_ascii_alphanumeric() || " .-_()".contains(c) { c } else { '_' }).collect();
                    reply_bytes(req, "application/octet-stream", data, Some(("Content-Disposition", format!("attachment; filename=\"{ascii}\""))))
                }
                Err(_) => reply_err(req, 404, "Datei fehlt"),
            }
        }
        // ---- reminders ----
        (Method::Put, ["api", "me", "notify"]) => {
            let b = body_json(&mut req);
            let Some(me) = user.clone() else { return reply_err(req, 400, "Nur mit Benutzerkonto") };
            let mut core = shared.lock().unwrap();
            if let Some(u) = core.settings.users.iter_mut().find(|u| u.name == me) {
                if let Some(s) = b["url"].as_str() {
                    u.notify_url = s.trim().to_string();
                }
                if let Some(d) = b["days"].as_u64() {
                    u.remind_days = d.clamp(1, 60) as u32;
                }
            }
            let _ = core.settings.save();
            drop(core);
            reply_json(req, 200, json!({"ok": true}));
        }
        (Method::Post, ["api", "me", "notify", "test"]) => {
            let Some(me) = user.clone() else { return reply_err(req, 400, "Nur mit Benutzerkonto") };
            let (url, base) = {
                let core = shared.lock().unwrap();
                (
                    core.settings.users.iter().find(|u| u.name == me).map(|u| u.notify_url.clone()).unwrap_or_default(),
                    core.settings.public_url.trim().trim_end_matches('/').to_string(),
                )
            };
            if url.trim().is_empty() {
                return reply_json(req, 200, json!({"ok": false, "message": "Bitte zuerst eine Adresse eintragen und speichern."}));
            }
            let click = if base.is_empty() { String::new() } else { format!("{base}/#fristen") };
            match crate::reminders::send(&url, "Papyrix: Test", "So sehen Erinnerungen an Fristen aus. 👍", &click) {
                Ok(()) => reply_json(req, 200, json!({"ok": true, "message": "Test geschickt – kam er an?"})),
                Err(e) => reply_json(req, 200, json!({"ok": false, "message": e})),
            }
        }
        (Method::Get, ["api", "documents", id]) => {
            let core = shared.lock().unwrap();
            match id.parse().ok().and_then(|i| core.lib.doc(i)).filter(|d| d.visible_to(user.as_deref())) {
                Some(d) => {
                    let mut v = with_rights(doc_json(d, "", true), d, &auth);
                    // possible duplicates the caller may see
                    let sim: Vec<Value> = d
                        .similar
                        .iter()
                        .filter_map(|s| core.lib.doc(*s))
                        .filter(|o| o.visible_to(user.as_deref()))
                        .map(|o| json!({"id": o.id, "title": o.title, "created": o.created, "correspondent": o.correspondent,
                            "can_manage": o.manageable_by(user.as_deref(), auth.admin)}))
                        .collect();
                    v["similar"] = json!(sim);
                    if d.merge_into != 0 {
                        v["merge_into_title"] = json!(core.lib.doc(d.merge_into).map(|o| o.title.clone()).unwrap_or_default());
                    }
                    drop(core);
                    reply_json(req, 200, v)
                }
                None => {
                    drop(core);
                    reply_err(req, 404, "Nicht gefunden")
                }
            }
        }
        (Method::Put, ["api", "documents", id]) => {
            let b = body_json(&mut req);
            let id: u64 = id.parse().unwrap_or(0);
            let mut core = shared.lock().unwrap();
            core.reload_if_changed();
            let ok = core.lib.doc(id).map(|d| d.visible_to(user.as_deref())).unwrap_or(false);
            if !ok {
                drop(core);
                return reply_err(req, 404, "Nicht gefunden");
            }
            let tags: Option<Vec<String>> = b["tags"]
                .as_array()
                .map(|a| a.iter().filter_map(|t| t.as_str().map(|s| s.trim().to_string())).filter(|s| !s.is_empty()).collect());
            if let Some(t) = &tags {
                for x in t {
                    core.lib.ensure_tag(x);
                }
            }
            if let Some(c) = b["correspondent"].as_str() {
                core.lib.ensure_correspondent(c);
            }
            if let Some(c) = b["document_type"].as_str() {
                core.lib.ensure_doc_type(c);
            }
            let me = user.clone().unwrap_or_default();
            if let Some(d) = core.lib.doc_mut(id) {
                if let Some(v) = b["title"].as_str() { d.title = v.trim().to_string(); }
                if let Some(v) = b["created"].as_str() { d.created = v.trim().to_string(); }
                if let Some(v) = b["correspondent"].as_str() { d.correspondent = v.trim().to_string(); }
                if let Some(v) = b["document_type"].as_str() { d.doc_type = v.trim().to_string(); }
                if let Some(v) = b["notes"].as_str() { d.notes = v.to_string(); }
                if let Some(t) = tags { d.tags = t; }
                if let Some(arr) = b["deadlines"].as_array() {
                    let old = d.deadlines.clone();
                    d.deadlines = arr
                        .iter()
                        .filter_map(|x| {
                            let date = x["date"].as_str()?.trim().to_string();
                            chrono::NaiveDate::parse_from_str(&date, "%Y-%m-%d").ok()?;
                            let kind = x["kind"].as_str().unwrap_or("Frist").trim().to_string();
                            let text = x["text"].as_str().unwrap_or("").trim().chars().take(200).collect::<String>();
                            let prev = old.iter().find(|o| o.date == date && o.kind == kind);
                            Some(crate::model::Deadline {
                                done: x["done"].as_bool().unwrap_or(false),
                                auto: prev.map(|p| p.auto && p.text == text).unwrap_or(false),
                                reminded: prev.map(|p| p.reminded.clone()).unwrap_or_default(),
                                date,
                                kind,
                                text,
                            })
                        })
                        .collect();
                    d.deadlines.sort_by(|a, b| a.date.cmp(&b.date));
                }
                if b["confirm_version"].as_bool() == Some(true) {
                    d.auto_merged.clear();
                }
                if let Some(n) = b["dismiss_similar"].as_u64() {
                    d.similar.retain(|s| *s != n);
                    if !d.not_similar.contains(&n) {
                        d.not_similar.push(n);
                    }
                }
                // only the owner decides who sees a document
                if d.manageable_by(user.as_deref(), auth.admin) {
                    if let Some(p) = b["private"].as_bool() {
                        d.private = p;
                    }
                    match b["visibility"].as_str() {
                        Some("privat") => { d.private = true; d.shared_with.clear(); }
                        Some("geteilt") => d.private = true,
                        Some("familie") => { d.private = false; d.shared_with.clear(); }
                        _ => {}
                    }
                    if let Some(a) = b["shared_with"].as_array() {
                        d.shared_with = a.iter().filter_map(|x| x.as_str()).map(|x| x.trim().to_string())
                            .filter(|x| !x.is_empty() && !x.eq_ignore_ascii_case(&d.owner)).collect();
                    }
                    if d.private && d.owner.is_empty() && !me.is_empty() { d.owner = me.clone(); }
                }
            }
            core.save();
            core.refile(id);
            let v = core.lib.doc(id).map(|d| with_rights(doc_json(d, "", true), d, &auth)).unwrap_or(Value::Null);
            drop(core);
            reply_json(req, 200, v);
        }
        (Method::Delete, ["api", "documents", id]) => {
            let id: u64 = id.parse().unwrap_or(0);
            let mut core = shared.lock().unwrap();
            let found = core.lib.doc(id).filter(|d| d.visible_to(user.as_deref())).cloned();
            let Some(d) = found else {
                drop(core);
                return reply_err(req, 404, "Nicht gefunden");
            };
            if !d.manageable_by(user.as_deref(), auth.admin) {
                drop(core);
                return reply_err(req, 403, "Nur wer das Dokument hochgeladen hat, darf es löschen");
            }
            core.delete(id);
            drop(core);
            reply_json(req, 200, json!({"ok": true}));
        }
        (Method::Post, ["api", "documents", id, "process"]) => {
            let id: u64 = id.parse().unwrap_or(0);
            let mut core = shared.lock().unwrap();
            let ok = core.lib.doc(id).map(|d| d.visible_to(user.as_deref())).unwrap_or(false);
            if ok {
                core.process_now(id);
            }
            drop(core);
            reply_json(req, if ok { 200 } else { 404 }, json!({"ok": ok}));
        }
        (Method::Get, ["api", "documents", id, kind]) if *kind == "file" || *kind == "thumb" => {
            let (doc, storage) = {
                let core = shared.lock().unwrap();
                (id.parse().ok().and_then(|i| core.lib.doc(i)).filter(|d| d.visible_to(user.as_deref())).cloned(), core.storage())
            };
            let Some(doc) = doc else { return reply_err(req, 404, "Nicht gefunden") };
            if *kind == "thumb" {
                match ensure_thumb(&storage, &doc).and_then(|p| std::fs::read(p).ok()) {
                    Some(data) => reply_bytes(req, "image/png", data, Some(("Cache-Control", "max-age=3600".into()))),
                    None => reply_err(req, 404, "Keine Vorschau"),
                }
            } else {
                match std::fs::read(storage.join(&doc.file)) {
                    Ok(data) => {
                        let ct = match doc.ext().as_str() {
                            "pdf" => "application/pdf",
                            "png" => "image/png",
                            "jpg" | "jpeg" => "image/jpeg",
                            "webp" => "image/webp",
                            "txt" | "md" => "text/plain; charset=utf-8",
                            _ => "application/octet-stream",
                        };
                        let name = std::path::Path::new(&doc.file).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                        let disp = if q.contains_key("download") { "attachment" } else { "inline" };
                        let ascii: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || " .-_()".contains(c) { c } else { '_' }).collect();
                        reply_bytes(req, ct, data, Some(("Content-Disposition", format!("{disp}; filename=\"{ascii}\""))));
                    }
                    Err(_) => reply_err(req, 404, "Datei fehlt"),
                }
            }
        }
        (Method::Post, ["api", "upload"]) => {
            let name = crate::model::sanitize(q.get("name").map(|s| s.as_str()).unwrap_or("upload.pdf"));
            let name = if name.trim_matches('.').is_empty() { "upload.pdf".into() } else { name };
            let version_of: u64 = q.get("version_of").and_then(|s| s.parse().ok()).unwrap_or(0);
            if version_of != 0 {
                let core = shared.lock().unwrap();
                let ok = core.lib.doc(version_of).map(|d| d.visible_to(user.as_deref()) && d.manageable_by(user.as_deref(), auth.admin)).unwrap_or(false);
                drop(core);
                if !ok {
                    return reply_err(req, 403, "Neue Versionen kann nur hochladen, wer das Dokument hochgeladen hat.");
                }
            }
            let mut data = vec![];
            let _ = req.as_reader().take(300_000_000).read_to_end(&mut data);
            if let Some(me) = &user {
                let core = shared.lock().unwrap();
                let quota = core.settings.users.iter().find(|u| &u.name == me).map(|u| u.quota_bytes(core.settings.default_quota_mb)).unwrap_or(u64::MAX);
                let used = core.lib.used_bytes(me);
                drop(core);
                if used + data.len() as u64 > quota {
                    let gb = |b: u64| if b >= 1_073_741_824 { format!("{:.1} GB", b as f64 / 1_073_741_824.0) } else { format!("{:.0} MB", (b as f64 / 1_048_576.0).ceil()) };
                    return reply_err(req, 413, &format!("Dein Speicher ist voll ({} von {} belegt). Bitte Dokumente löschen oder den Verwalter fragen.", gb(used), gb(quota)));
                }
            }
            let storage = shared.lock().unwrap().storage();
            let via = q.get("via").cloned().unwrap_or_else(|| "Browser".into());
            let mark_upload = |core: &mut crate::engine::Core, id: u64, source: String, merge: u64| {
                if let Some(d) = core.lib.doc_mut(id) {
                    d.source = source;
                    d.merge_into = merge;
                }
            };
            if crate::zip::is_zip_name(&name) || data.starts_with(b"PK\x03\x04") && name.to_lowercase().ends_with(".zip") {
                if version_of != 0 {
                    return reply_err(req, 400, "Eine neue Version muss eine einzelne Datei sein, kein ZIP.");
                }
                // unpack without holding the lock (big archives take a moment)
                let tmp = storage.join("_upload").join(format!("zip{}", crate::model::random_token(6)));
                let unpacked = crate::zip::unpack(&data, &tmp);
                drop(data);
                let u = match unpacked {
                    Ok(u) => u,
                    Err(e) => {
                        let _ = std::fs::remove_dir_all(&tmp);
                        let _ = std::fs::remove_dir(storage.join("_upload"));
                        return reply_err(req, 400, &e);
                    }
                };
                if let Some(me) = &user {
                    let core = shared.lock().unwrap();
                    let quota = core.settings.users.iter().find(|u| &u.name == me).map(|u| u.quota_bytes(core.settings.default_quota_mb)).unwrap_or(u64::MAX);
                    let used = core.lib.used_bytes(me);
                    drop(core);
                    if used + u.total_bytes > quota {
                        let _ = std::fs::remove_dir_all(&tmp);
                        let _ = std::fs::remove_dir(storage.join("_upload"));
                        return reply_err(req, 413, &format!("Der Inhalt des ZIPs ({:.0} MB) passt nicht mehr in deinen Speicher.", (u.total_bytes as f64 / 1_048_576.0).ceil()));
                    }
                }
                let mut ids = vec![];
                let mut unchanged = vec![];
                let mut skipped: Vec<Value> = u.skipped.iter().map(|(n, r)| json!({"name": n, "reason": r})).collect();
                let batch = crate::model::random_token(6);
                let mut core = shared.lock().unwrap();
                for (f, inner) in &u.files {
                    match core.import_as(f, true, user.as_deref()) {
                        Ok(id) => {
                            mark_upload(&mut core, id, format!("Hochgeladen ({via}, aus {name})"), 0);
                            if let Some(d) = core.lib.doc_mut(id) {
                                d.batch = batch.clone();
                            }
                            ids.push(id);
                        }
                        Err(e) if e.starts_with("Unverändert") || e.contains("Papierkorb") => unchanged.push(json!({"name": inner, "reason": e})),
                        Err(e) => skipped.push(json!({"name": inner, "reason": e})),
                    }
                }
                core.log(format!("ZIP „{name}“: {} Dokument(e) aufgenommen, {} unverändert, {} übersprungen", ids.len(), unchanged.len(), skipped.len()), false);
                core.save();
                drop(core);
                let _ = std::fs::remove_dir_all(&tmp);
                let _ = std::fs::remove_dir(storage.join("_upload"));
                return reply_json(req, 200, json!({"zip": true, "ids": ids, "imported": ids.len(), "unchanged": unchanged, "skipped": skipped}));
            }
            let staging = storage.join("_upload");
            let tmpdir = staging.join(crate::model::random_token(12));
            let tmp = tmpdir.join(&name);
            if std::fs::create_dir_all(&tmpdir).and_then(|_| std::fs::write(&tmp, &data)).is_err() {
                let _ = std::fs::remove_dir_all(&tmpdir);
                return reply_err(req, 500, "Konnte Datei nicht speichern");
            }
            let mut core = shared.lock().unwrap();
            let r = core.import_as(&tmp, true, user.as_deref());
            let _ = std::fs::remove_dir_all(&tmpdir);
            let _ = std::fs::remove_dir(&staging);
            match r {
                Ok(id) => {
                    mark_upload(&mut core, id, format!("Hochgeladen ({via})"), version_of);
                    core.save();
                    drop(core);
                    reply_json(req, 200, json!({"id": id}))
                }
                Err(e) => {
                    drop(core);
                    reply_err(req, 409, &e)
                }
            }
        }
        (Method::Get, ["api", "library"]) => {
            // full mirror for the desktop client, only when something changed
            let since: u64 = q.get("since").and_then(|s| s.parse().ok()).unwrap_or(0);
            let mut core = shared.lock().unwrap();
            core.reload_if_changed();
            let busy = core.busy.as_ref().map(|(id, s)| json!({"id": id, "stage": s}));
            let log: Vec<Value> = core.log.iter().take(100).map(|l| json!({"time": l.time, "text": l.text, "error": l.error})).collect();
            let mut v = json!({"version": core.lib_version, "busy": busy, "log": log, "user": user, "admin": auth.admin});
            if since == core.lib_version {
                v["unchanged"] = json!(true);
            } else {
                let mut lib = core.lib.clone();
                lib.documents.retain(|d| d.visible_to(user.as_deref()));
                lib.trash.clear();
                v["library"] = serde_json::to_value(&lib).unwrap_or(Value::Null);
            }
            drop(core);
            reply_json(req, 200, v);
        }
        (Method::Put, ["api", "library-meta"]) => {
            // tags (with colours), correspondents, document types and – for admins – rules
            let b = body_json(&mut req);
            let mut core = shared.lock().unwrap();
            core.reload_if_changed();
            if let Ok(t) = serde_json::from_value::<Vec<crate::model::Tag>>(b["tags"].clone()) {
                core.lib.tags = t;
            }
            if let Ok(c) = serde_json::from_value::<Vec<String>>(b["correspondents"].clone()) {
                core.lib.correspondents = c;
            }
            if let Ok(c) = serde_json::from_value::<Vec<String>>(b["doc_types"].clone()) {
                core.lib.doc_types = c;
            }
            if auth.admin {
                if let Ok(r) = serde_json::from_value::<Vec<crate::model::Rule>>(b["rules"].clone()) {
                    core.lib.rules = r;
                }
            }
            core.save();
            drop(core);
            reply_json(req, 200, json!({"ok": true}));
        }
        (Method::Get, ["api", "meta"]) => {
            let mut core = shared.lock().unwrap();
            core.reload_if_changed();
            let visible: Vec<_> = core.lib.documents.iter().filter(|d| d.visible_to(user.as_deref())).collect();
            let tags: Vec<Value> = core.lib.tags.iter().map(|t| json!({
                "name": t.name, "color": format!("#{:02x}{:02x}{:02x}", t.color[0], t.color[1], t.color[2]),
                "count": visible.iter().filter(|d| d.tags.contains(&t.name)).count()
            })).collect();
            let corrs: Vec<Value> = core.lib.correspondents.iter().map(|c| json!({
                "name": c, "count": visible.iter().filter(|d| &d.correspondent == c).count()})).collect();
            let types: Vec<Value> = core.lib.doc_types.iter().map(|c| json!({
                "name": c, "count": visible.iter().filter(|d| &d.doc_type == c).count()})).collect();
            let inbox = visible.iter().filter(|d| !matches!(d.status, Status::Done)).count();
            let untagged = visible.iter().filter(|d| d.tags.is_empty()).count();
            let today = chrono::Local::now().date_naive();
            let due = visible
                .iter()
                .flat_map(|d| d.deadlines.iter())
                .filter(|f| !f.done)
                .filter_map(|f| chrono::NaiveDate::parse_from_str(&f.date, "%Y-%m-%d").ok())
                .filter(|dt| { let l = (*dt - today).num_days(); (-60..=7).contains(&l) })
                .count();
            let trash = core.lib.trash.iter().filter(|d| d.visible_to(user.as_deref())).count();
            let dupes = visible.iter().filter(|d| d.similar.iter().any(|s| core.lib.doc(*s).map(|o| o.visible_to(user.as_deref())).unwrap_or(false))).count();
            let busy = core.busy.as_ref().map(|(id, s)| json!({"id": id, "stage": s}));
            let log: Vec<Value> = core.log.iter().take(40).map(|l| json!({"time": l.time, "text": l.text, "error": l.error})).collect();
            let v = json!({"total": visible.len(), "inbox": inbox, "untagged": untagged, "due": due, "trash": trash, "dupes": dupes, "tags": tags,
                "correspondents": corrs, "types": types, "busy": busy, "log": log});
            drop(core);
            reply_json(req, 200, v);
        }
        (Method::Post, ["api", "meta"]) => {
            let b = body_json(&mut req);
            let kind = b["kind"].as_str().unwrap_or("");
            let action = b["action"].as_str().unwrap_or("");
            let name = b["name"].as_str().unwrap_or("").trim().to_string();
            let mut core = shared.lock().unwrap();
            core.reload_if_changed();
            match (kind, action) {
                ("tag", "add") => core.lib.ensure_tag(&name),
                ("correspondent", "add") => core.lib.ensure_correspondent(&name),
                ("type", "add") => core.lib.ensure_doc_type(&name),
                ("tag", "delete") => {
                    core.lib.tags.retain(|t| t.name != name);
                    for d in core.lib.documents.iter_mut() { d.tags.retain(|t| t != &name); }
                }
                ("correspondent", "delete") => core.lib.correspondents.retain(|t| t != &name),
                ("type", "delete") => core.lib.doc_types.retain(|t| t != &name),
                _ => {}
            }
            core.save();
            drop(core);
            reply_json(req, 200, json!({"ok": true}));
        }
        (Method::Get, ["api", "settings"]) if auth.admin => {
            let core = shared.lock().unwrap();
            let mut v = serde_json::to_value(&core.settings).unwrap();
            for k in ["api_key", "ocr_key", "mail_pass", "server_token", "backup_pass", "sso_client_secret"] {
                if v[k].as_str().map(|s| !s.is_empty()).unwrap_or(false) {
                    v[k] = json!("••••••");
                }
            }
            v["users"] = users_json(&core);
            drop(core);
            reply_json(req, 200, v);
        }
        (Method::Put, ["api", "settings"]) if auth.admin => {
            let b = body_json(&mut req);
            let mut core = shared.lock().unwrap();
            let mut cur = serde_json::to_value(&core.settings).unwrap();
            if let Value::Object(m) = b {
                for (k, v) in m {
                    if k == "users" || k == "storage_dir" || k == "server_addr" || v == json!("••••••") {
                        continue;
                    }
                    cur[k] = v;
                }
            }
            match serde_json::from_value(cur) {
                Ok(s) => {
                    core.settings = s;
                    let _ = core.settings.save();
                    core.log("Einstellungen im Browser geändert", false);
                    drop(core);
                    reply_json(req, 200, json!({"ok": true}));
                }
                Err(e) => {
                    drop(core);
                    reply_err(req, 400, &e.to_string())
                }
            }
        }
        (Method::Post, ["api", "sso", "test"]) if auth.admin => {
            let s = shared.lock().unwrap().settings.clone();
            let redirect = crate::sso::redirect_uri(&s, &request_base(&req));
            match crate::sso::discover(&s) {
                Ok(d) => {
                    let mut msg = format!("Anbieter gefunden: {}", d.issuer);
                    if s.sso_client_id.trim().is_empty() {
                        msg.push_str(" – jetzt noch Client-ID und Geheimnis eintragen.");
                    }
                    reply_json(req, 200, json!({"ok": true, "message": msg, "redirect_uri": redirect}))
                }
                Err(e) => reply_json(req, 200, json!({"ok": false, "message": e, "redirect_uri": redirect})),
            }
        }
        (Method::Get, ["api", "backup"]) if auth.admin => {
            let storage = shared.lock().unwrap().storage();
            let st = crate::backup::status(&storage);
            let has_rsync = crate::ai::has_tool("rsync");
            reply_json(req, 200, json!({"status": st, "rsync": has_rsync, "storage": storage.display().to_string(),
                "config": crate::model::Settings::config_path().display().to_string()}));
        }
        (Method::Post, ["api", "backup", "run"]) if auth.admin => {
            let storage = shared.lock().unwrap().storage();
            if crate::backup::status(&storage).running {
                return reply_err(req, 409, "Eine Sicherung läuft gerade schon.");
            }
            crate::backup::run_in_background(shared.clone());
            reply_json(req, 200, json!({"ok": true}));
        }
        (Method::Post, ["api", "backup", "test"]) if auth.admin => {
            let s = shared.lock().unwrap().settings.clone();
            match crate::backup::test(&s) {
                Ok(m) => reply_json(req, 200, json!({"ok": true, "message": m})),
                Err(e) => reply_json(req, 200, json!({"ok": false, "message": e})),
            }
        }
        (Method::Get, ["api", "ai", "models"]) if auth.admin => {
            let s = shared.lock().unwrap().settings.clone();
            reply_json(req, 200, json!(crate::ai::model_choices(&s)));
        }
        (Method::Post, ["api", "test-ai"]) if auth.admin => {
            let s = shared.lock().unwrap().settings.clone();
            match crate::ai::test_connection(&s.base_url, &s.api_key) {
                Ok(m) => reply_json(req, 200, json!({"ok": true, "message": m})),
                Err(e) => reply_json(req, 200, json!({"ok": false, "message": e})),
            }
        }
        (Method::Post, ["api", "mail", "fetch"]) if auth.admin => {
            let sh = shared.clone();
            std::thread::spawn(move || crate::mail::run_and_log(&sh));
            reply_json(req, 200, json!({"ok": true}));
        }
        (Method::Post, ["api", "users"]) if auth.admin => {
            let b = body_json(&mut req);
            let name = b["name"].as_str().unwrap_or("").trim().to_string();
            let pass = b["password"].as_str().unwrap_or("");
            if name.is_empty() || pass.len() < 6 {
                return reply_err(req, 400, "Name und Passwort (mind. 6 Zeichen) angeben");
            }
            let mut core = shared.lock().unwrap();
            if core.settings.users.iter().any(|u| u.name.eq_ignore_ascii_case(&name)) {
                drop(core);
                return reply_err(req, 409, "Diesen Namen gibt es schon");
            }
            let email = b["email"].as_str().unwrap_or("").trim();
            if let Err(e) = check_account_email(&core.settings.users, &name, email) {
                return reply_err(req, 400, e);
            }
            let admin = b["admin"].as_bool().unwrap_or(false) || core.settings.users.is_empty();
            let mut u = User::new(&name, pass, admin);
            u.email = email.to_owned();
            u.reader = b["reader"].as_bool().unwrap_or(false) && !admin;
            u.quota_mb = b["quota_mb"].as_u64().unwrap_or(0);
            core.settings.users.push(u);
            let _ = core.settings.save();
            core.log(format!("Benutzer angelegt: {name}"), false);
            drop(core);
            reply_json(req, 200, json!({"ok": true}));
        }
        (Method::Get, ["api", "users"]) if auth.admin => {
            let core = shared.lock().unwrap();
            let v = json!({"users": users_json(&core), "default_quota_mb": core.settings.default_quota_mb, "default_private": core.settings.default_private});
            drop(core);
            reply_json(req, 200, v);
        }
        (Method::Put, ["api", "users", name]) if auth.admin => {
            let name = decode(name);
            let b = body_json(&mut req);
            let mut core = shared.lock().unwrap();
            let admins = core.settings.users.iter().filter(|u| u.admin).count();
            let Some(index) = core.settings.users.iter().position(|u| u.name == name) else {
                drop(core);
                return reply_err(req, 404, "Benutzer nicht gefunden");
            };
            let email = b["email"].as_str().map(str::trim);
            if let Some(email) = email {
                if !core.settings.users[index].sso_sub.is_empty() {
                    return reply_err(req, 400, "Die E-Mail-Adresse kommt vom Anmeldedienst.");
                }
                if let Err(e) = check_account_email(&core.settings.users, &name, email) {
                    return reply_err(req, 400, e);
                }
            }
            let u = &mut core.settings.users[index];
            if let Some(q) = b["quota_mb"].as_u64() {
                u.quota_mb = q;
            }
            if let Some(a) = b["admin"].as_bool() {
                if !a && u.admin && admins <= 1 {
                    drop(core);
                    return reply_err(req, 400, "Mindestens ein Verwalter muss bleiben");
                }
                u.admin = a;
                if a {
                    u.reader = false;
                }
            }
            if let Some(r) = b["reader"].as_bool() {
                u.reader = r && !u.admin;
            }
            if let Some(p) = b["password"].as_str().filter(|p| !p.is_empty()) {
                if p.len() < 6 {
                    drop(core);
                    return reply_err(req, 400, "Passwort braucht mindestens 6 Zeichen");
                }
                u.set_password(p);
                // log the person out everywhere
                sessions.lock().unwrap().retain(|_, n| n != &name);
            }
            if let Some(email) = email {
                u.email = email.to_owned();
            }
            let _ = core.settings.save();
            core.log(format!("Benutzer geändert: {name}"), false);
            drop(core);
            reply_json(req, 200, json!({"ok": true}));
        }
        (Method::Put, ["api", "family-defaults"]) if auth.admin => {
            let b = body_json(&mut req);
            let mut core = shared.lock().unwrap();
            if let Some(q) = b["default_quota_mb"].as_u64() {
                core.settings.default_quota_mb = q.max(1);
            }
            if let Some(p) = b["default_private"].as_bool() {
                core.settings.default_private = p;
            }
            let _ = core.settings.save();
            drop(core);
            reply_json(req, 200, json!({"ok": true}));
        }
        (Method::Delete, ["api", "users", name]) if auth.admin => {
            let name = decode(name);
            let mut core = shared.lock().unwrap();
            let is_last_admin = core.settings.users.iter().filter(|u| u.admin).count() <= 1
                && core.settings.users.iter().any(|u| u.name == name && u.admin);
            if is_last_admin {
                drop(core);
                return reply_err(req, 400, "Der letzte Verwalter kann nicht entfernt werden");
            }
            sessions.lock().unwrap().retain(|_, n| n != &name);
            core.settings.users.retain(|u| u.name != name);
            let _ = core.settings.save();
            drop(core);
            reply_json(req, 200, json!({"ok": true}));
        }
        (Method::Get, ["api", "my-token"]) => {
            let core = shared.lock().unwrap();
            let t = user.as_ref().and_then(|n| core.settings.users.iter().find(|u| &u.name == n)).map(|u| u.api_token.clone());
            drop(core);
            reply_json(req, 200, json!({"token": t}));
        }
        _ => reply_err(req, if auth.admin { 404 } else { 403 }, "Nicht gefunden oder keine Berechtigung"),
    }
}

fn with_rights(mut v: Value, d: &crate::model::Document, auth: &Auth) -> Value {
    v["can_manage"] = json!(d.manageable_by(auth.user.as_deref(), auth.admin));
    v["can_edit"] = json!(!auth.reader);
    v
}

fn check_account_email(users: &[User], name: &str, email: &str) -> Result<(), &'static str> {
    if email.is_empty() {
        return Ok(());
    }
    let valid = email.split_once('@').is_some_and(|(local, domain)| {
        !local.is_empty() && !domain.is_empty() && !domain.contains('@')
    }) && !email.chars().any(|c| c.is_whitespace() || c.is_control() || "<>,;".contains(c));
    if !valid {
        return Err("Bitte eine gültige E-Mail-Adresse eingeben.");
    }
    if users.iter().any(|u| u.name != name && u.email.trim().eq_ignore_ascii_case(email)) {
        return Err("Die E-Mail-Adresse ist bereits einem anderen Konto zugeordnet.");
    }
    Ok(())
}

fn users_json(core: &crate::engine::Core) -> Value {
    let s = &core.settings;
    json!(s.users.iter().map(|u| json!({
        "name": u.name, "admin": u.admin, "reader": u.reader, "quota_mb": u.quota_mb, "sso": !u.sso_sub.is_empty(), "email": u.email,
        "display_name": u.display_name, "given_name": u.given_name, "family_name": u.family_name, "picture": u.picture,
        "groups": u.groups, "profile": u.profile, "shown_name": u.shown_name(),
        "quota_bytes": u.quota_bytes(s.default_quota_mb), "used_bytes": core.lib.used_bytes(&u.name),
        "documents": core.lib.documents.iter().filter(|d| d.owner.eq_ignore_ascii_case(&u.name)).count()
    })).collect::<Vec<_>>())
}

fn doc_json(d: &crate::model::Document, q: &str, full: bool) -> Value {
    let (status, error) = match &d.status {
        Status::Done => ("done", String::new()),
        Status::Pending => ("pending", String::new()),
        Status::Processing => ("processing", String::new()),
        Status::Failed(e) => ("failed", e.clone()),
    };
    let mut v = json!({
        "id": d.id, "title": d.title, "created": d.created, "added": d.added, "correspondent": d.correspondent,
        "document_type": d.doc_type, "tags": d.tags, "summary": d.summary, "status": status, "error": error,
        "owner": d.owner, "private": d.private, "shared_with": d.shared_with, "visibility": d.visibility(), "ext": d.ext(), "file": d.file, "source": d.source,
        "original_name": d.original_name, "size": d.size,
        "snippet": if q.trim().is_empty() { String::new() } else { snippet(&d.content, q, 180) }
    });
    let today = chrono::Local::now().date_naive();
    v["deadlines"] = json!(d
        .deadlines
        .iter()
        .map(|f| {
            let left = chrono::NaiveDate::parse_from_str(&f.date, "%Y-%m-%d").map(|x| (x - today).num_days()).unwrap_or(0);
            json!({"date": f.date, "kind": f.kind, "text": f.text, "done": f.done, "auto": f.auto, "days_left": left})
        })
        .collect::<Vec<_>>());
    v["versions"] = json!(d
        .versions
        .iter()
        .map(|x| json!({"name": x.original_name, "replaced": x.added, "size": x.size, "source": x.source}))
        .collect::<Vec<_>>());
    v["merge_into"] = json!(d.merge_into);
    v["auto_merged"] = json!(d.auto_merged);
    v["has_similar"] = json!(!d.similar.is_empty());
    if full {
        v["content"] = json!(d.content);
        v["notes"] = json!(d.notes);
    }
    v
}
