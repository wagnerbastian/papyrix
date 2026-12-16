//! MCP server: search, read and edit documents.
//! Works over stdio (`ablage-server --mcp`) and over HTTP (`POST /mcp` in server mode).
//! The same tools power the built-in chat assistant (`POST /api/chat`).

use crate::engine::Shared;
use crate::model::{search_score, snippet, Document, Status};
use serde_json::{json, Value};
use std::io::{BufRead, Write};

pub const PROTOCOL: &str = "2025-06-18";

/// Who is calling a tool and what they may do.
#[derive(Clone, Debug)]
pub struct Caller {
    /// None = nobody has an account (or local stdio without --user): sees everything.
    pub user: Option<String>,
    pub admin: bool,
    /// Readers may look but not change anything.
    pub read_only: bool,
    /// Shown in the activity log, e.g. "Assistent" or "MCP".
    pub via: String,
}

impl Caller {
    fn name(&self) -> &str {
        self.user.as_deref().unwrap_or("")
    }
    fn label(&self) -> String {
        match &self.user {
            Some(u) => format!("{} ({u})", self.via),
            None => self.via.clone(),
        }
    }
}

fn str_list(desc: &str) -> Value {
    json!({"type": "array", "items": {"type": "string"}, "description": desc})
}

pub fn tools() -> Value {
    json!([
        {
            "name": "search_documents",
            "description": "Volltextsuche im Dokumentenarchiv (Titel, Inhalt, Tags, Korrespondent). Liefert Treffer mit ID, Datum, Korrespondent, Typ, Tags und Textausschnitt. Leere Suche = neueste Dokumente.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "Suchwörter, leer = alle"},
                    "tag": {"type": "string", "description": "Nur Dokumente mit diesem Tag"},
                    "correspondent": {"type": "string", "description": "Nur von diesem Korrespondenten"},
                    "document_type": {"type": "string", "description": "Nur dieser Dokumenttyp"},
                    "date_from": {"type": "string", "description": "Ab Datum YYYY-MM-DD"},
                    "date_to": {"type": "string", "description": "Bis Datum YYYY-MM-DD"},
                    "limit": {"type": "integer", "description": "Maximale Trefferzahl (Standard 20)"}
                }
            },
            "annotations": {"readOnlyHint": true}
        },
        {
            "name": "get_document",
            "description": "Liest ein Dokument vollständig: Metadaten, Sichtbarkeit, Zusammenfassung, Notizen und den erkannten Text.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "integer"},
                    "max_chars": {"type": "integer", "description": "Text kürzen auf so viele Zeichen (Standard 30000)"}
                },
                "required": ["id"]
            },
            "annotations": {"readOnlyHint": true}
        },
        {
            "name": "list_metadata",
            "description": "Listet alle Tags, Korrespondenten und Dokumenttypen mit Anzahl der Dokumente.",
            "inputSchema": {"type": "object", "properties": {}},
            "annotations": {"readOnlyHint": true}
        },
        {
            "name": "list_open_documents",
            "description": "Listet Dokumente, die noch Arbeit brauchen: in Verarbeitung, fehlgeschlagen, ohne Tags, ohne Korrespondent oder ohne Dokumenttyp.",
            "inputSchema": {"type": "object", "properties": {"limit": {"type": "integer", "description": "Standard 30"}}},
            "annotations": {"readOnlyHint": true}
        },
        {
            "name": "list_deadlines",
            "description": "Listet anstehende Fristen und Termine aus den Dokumenten (Zahlungen, Kündigungsfristen, Garantieenden, Einspruchsfristen, Termine), sortiert nach Datum, mit Tagen bis dahin.",
            "inputSchema": {"type": "object", "properties": {
                "days": {"type": "integer", "description": "Nur Fristen in den nächsten so vielen Tagen (Standard 90)"},
                "include_done": {"type": "boolean", "description": "Auch erledigte Fristen zeigen"}
            }},
            "annotations": {"readOnlyHint": true}
        },
        {
            "name": "update_document",
            "description": "Ändert ein Dokument. Nur angegebene Felder werden geändert. Tags: 'tags' ersetzt alle, 'add_tags'/'remove_tags' ändern einzeln. Neue Korrespondenten, Typen und Tags werden automatisch angelegt; vorhandene Schreibweisen bevorzugen (siehe list_metadata). Danach wird die Datei passend neu einsortiert.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "integer"},
                    "title": {"type": "string"},
                    "date": {"type": "string", "description": "Dokumentdatum YYYY-MM-DD"},
                    "correspondent": {"type": "string"},
                    "document_type": {"type": "string"},
                    "notes": {"type": "string", "description": "Ersetzt die Notizen"},
                    "append_note": {"type": "string", "description": "Hängt eine Zeile an die Notizen an"},
                    "tags": str_list("Ersetzt alle Tags"),
                    "add_tags": str_list("Tags hinzufügen"),
                    "remove_tags": str_list("Tags entfernen")
                },
                "required": ["id"]
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "idempotentHint": true}
        },
        {
            "name": "tag_documents",
            "description": "Fügt mehreren Dokumenten auf einmal Tags hinzu oder entfernt sie.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "ids": {"type": "array", "items": {"type": "integer"}},
                    "add_tags": str_list("Tags hinzufügen"),
                    "remove_tags": str_list("Tags entfernen")
                },
                "required": ["ids"]
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "idempotentHint": true}
        },
        {
            "name": "set_visibility",
            "description": "Legt fest, wer ein Dokument sieht: 'privat' (nur Besitzer), 'geteilt' (Besitzer plus shared_with) oder 'familie' (alle). Nur der Besitzer des Dokuments darf das.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "integer"},
                    "visibility": {"type": "string", "enum": ["privat", "geteilt", "familie"]},
                    "shared_with": str_list("Namen der Familienmitglieder bei 'geteilt'")
                },
                "required": ["id", "visibility"]
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "idempotentHint": true}
        },
        {
            "name": "create_category",
            "description": "Legt einen neuen Tag, Korrespondenten oder Dokumenttyp an.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "kind": {"type": "string", "enum": ["tag", "correspondent", "document_type"]},
                    "name": {"type": "string"}
                },
                "required": ["kind", "name"]
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "idempotentHint": true}
        },
        {
            "name": "reprocess_document",
            "description": "Lässt ein Dokument neu erkennen und von der KI neu einordnen (Texterkennung, Tags, Korrespondent, Typ, Titel).",
            "inputSchema": {"type": "object", "properties": {"id": {"type": "integer"}}, "required": ["id"]},
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "idempotentHint": true}
        }
    ])
}

pub fn is_write_tool(name: &str) -> bool {
    matches!(name, "update_document" | "tag_documents" | "set_visibility" | "create_category" | "reprocess_document")
}

/// Tools this caller may use (readers get only the reading ones).
pub fn tools_for(caller: &Caller) -> Vec<Value> {
    tools()
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| !caller.read_only || !is_write_tool(t["name"].as_str().unwrap_or("")))
        .cloned()
        .collect()
}

/// Handles one JSON-RPC message for the given caller.
pub fn handle(shared: &Shared, msg: &Value, caller: &Caller) -> Option<Value> {
    let id = msg.get("id").cloned();
    let method = msg["method"].as_str().unwrap_or("");
    let id = id?; // notifications get no answer
    let result = match method {
        "initialize" => {
            let v = msg["params"]["protocolVersion"].as_str().unwrap_or(PROTOCOL);
            let hint = if caller.read_only {
                "Dokumentenarchiv der Familie. Nutze search_documents zum Finden und get_document zum Lesen. Dieses Konto darf nur lesen."
            } else {
                "Dokumentenarchiv der Familie. Nutze search_documents zum Finden, get_document zum Lesen und update_document / tag_documents zum Bearbeiten. Vorhandene Tags, Korrespondenten und Typen stehen in list_metadata."
            };
            Ok(json!({
                "protocolVersion": v,
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {"name": "ablage", "title": "Papyrix – Dokumentenarchiv", "version": env!("CARGO_PKG_VERSION")},
                "instructions": hint
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": tools_for(caller)})),
        "tools/call" => {
            let name = msg["params"]["name"].as_str().unwrap_or("");
            let args = &msg["params"]["arguments"];
            match call_tool(shared, name, args, caller) {
                Ok(text) => Ok(json!({"content": [{"type": "text", "text": text}], "isError": false})),
                Err(e) => Ok(json!({"content": [{"type": "text", "text": e}], "isError": true})),
            }
        }
        "resources/list" => Ok(json!({"resources": []})),
        "prompts/list" => Ok(json!({"prompts": []})),
        _ => Err(json!({"code": -32601, "message": format!("Unbekannte Methode: {method}")})),
    };
    Some(match result {
        Ok(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}),
        Err(e) => json!({"jsonrpc": "2.0", "id": id, "error": e}),
    })
}

fn status_text(d: &Document) -> String {
    match &d.status {
        Status::Done => "fertig".to_string(),
        Status::Pending => "wartet".into(),
        Status::Processing => "in Verarbeitung".into(),
        Status::Failed(e) => format!("Fehler: {e}"),
    }
}

fn brief(d: &Document) -> Value {
    json!({
        "id": d.id, "title": d.title, "date": d.created, "correspondent": d.correspondent,
        "document_type": d.doc_type, "tags": d.tags, "status": status_text(d)
    })
}

fn strings(v: &Value) -> Option<Vec<String>> {
    v.as_array().map(|a| {
        a.iter().filter_map(|t| t.as_str()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
    })
}

/// Uses the existing spelling of a name if there is one (case-insensitive).
fn canonical(list: &[String], name: &str) -> String {
    let name = name.trim();
    list.iter().find(|c| c.eq_ignore_ascii_case(name)).cloned().unwrap_or_else(|| name.to_string())
}

fn pretty(v: Value) -> String {
    serde_json::to_string_pretty(&v).unwrap()
}

pub fn call_tool(shared: &Shared, name: &str, args: &Value, caller: &Caller) -> Result<String, String> {
    let user = caller.user.as_deref();
    let mut core = shared.lock().unwrap();
    core.reload_if_changed();
    if is_write_tool(name) && caller.read_only {
        return Err("Dieses Konto darf nur lesen, nicht ändern.".into());
    }
    let s = |k: &str| args[k].as_str().unwrap_or("").trim().to_lowercase();
    let want_id = |k: &str| args[k].as_u64().ok_or(format!("Parameter {k} fehlt"));
    match name {
        "search_documents" => {
            let lib = &core.lib;
            let q = args["query"].as_str().unwrap_or("");
            let (tag, corr, typ, from, to) = (s("tag"), s("correspondent"), s("document_type"), s("date_from"), s("date_to"));
            let limit = args["limit"].as_u64().unwrap_or(20).clamp(1, 200) as usize;
            let mut hits: Vec<_> = lib
                .documents
                .iter()
                .filter(|d| d.visible_to(user))
                .filter(|d| tag.is_empty() || d.tags.iter().any(|t| t.to_lowercase() == tag))
                .filter(|d| corr.is_empty() || d.correspondent.to_lowercase().contains(&corr))
                .filter(|d| typ.is_empty() || d.doc_type.to_lowercase() == typ)
                .filter(|d| from.is_empty() || d.created.as_str() >= from.as_str())
                .filter(|d| to.is_empty() || d.created.as_str() <= to.as_str())
                .filter_map(|d| search_score(d, q).map(|sc| (sc, d)))
                .collect();
            hits.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.created.cmp(&a.1.created)));
            let total = hits.len();
            let items: Vec<Value> = hits
                .iter()
                .take(limit)
                .map(|(_, d)| {
                    let mut v = brief(d);
                    v["summary"] = json!(d.summary);
                    v["excerpt"] = json!(snippet(&d.content, q, 220));
                    v
                })
                .collect();
            Ok(pretty(json!({"total": total, "results": items})))
        }
        "get_document" => {
            let id = want_id("id")?;
            let d = core.lib.doc(id).filter(|d| d.visible_to(user)).ok_or(format!("Dokument {id} nicht gefunden"))?;
            let max = args["max_chars"].as_u64().unwrap_or(30000) as usize;
            let text: String = d.content.chars().take(max).collect();
            Ok(pretty(json!({
                "id": d.id, "title": d.title, "date": d.created, "added": d.added,
                "correspondent": d.correspondent, "document_type": d.doc_type, "tags": d.tags,
                "summary": d.summary, "notes": d.notes, "file": d.file, "source": d.source,
                "owner": d.owner, "visibility": d.visibility(), "shared_with": d.shared_with,
                "you_may_change_visibility": d.manageable_by(user, caller.admin),
                "status": status_text(d), "truncated": d.content.chars().count() > max, "content": text
            })))
        }
        "list_metadata" => {
            let lib = &core.lib;
            let visible: Vec<_> = lib.documents.iter().filter(|d| d.visible_to(user)).collect();
            let count = |f: &dyn Fn(&Document) -> bool| visible.iter().filter(|d| f(d)).count();
            let tags: Vec<Value> =
                lib.tags.iter().map(|t| json!({"name": t.name, "documents": count(&|d| d.tags.contains(&t.name))})).collect();
            let corrs: Vec<Value> =
                lib.correspondents.iter().map(|c| json!({"name": c, "documents": count(&|d| &d.correspondent == c)})).collect();
            let types: Vec<Value> =
                lib.doc_types.iter().map(|c| json!({"name": c, "documents": count(&|d| &d.doc_type == c)})).collect();
            let family: Vec<&str> = core.settings.users.iter().map(|u| u.name.as_str()).collect();
            Ok(pretty(json!({
                "documents": visible.len(), "tags": tags, "correspondents": corrs, "document_types": types,
                "family_members": family, "you": user
            })))
        }
        "list_open_documents" => {
            let limit = args["limit"].as_u64().unwrap_or(30).clamp(1, 200) as usize;
            let mut open: Vec<Value> = Vec::new();
            for d in core.lib.documents.iter().rev().filter(|d| d.visible_to(user)) {
                let mut why = Vec::new();
                match d.status {
                    Status::Done => {}
                    _ => why.push(status_text(d)),
                }
                if d.tags.is_empty() { why.push("keine Tags".into()); }
                if d.correspondent.is_empty() { why.push("kein Korrespondent".into()); }
                if d.doc_type.is_empty() { why.push("kein Dokumenttyp".into()); }
                if !why.is_empty() {
                    let mut v = brief(d);
                    v["missing"] = json!(why);
                    open.push(v);
                }
            }
            let total = open.len();
            open.truncate(limit);
            Ok(pretty(json!({"total": total, "documents": open})))
        }
        "list_deadlines" => {
            let days = args["days"].as_i64().unwrap_or(90);
            let done = args["include_done"].as_bool().unwrap_or(false);
            let today = chrono::Local::now().date_naive();
            let mut out: Vec<Value> = vec![];
            for d in core.lib.documents.iter().filter(|d| d.visible_to(user)) {
                for f in d.deadlines.iter().filter(|f| done || !f.done) {
                    let Ok(dt) = chrono::NaiveDate::parse_from_str(&f.date, "%Y-%m-%d") else { continue };
                    let left = (dt - today).num_days();
                    if left > days || left < -60 {
                        continue;
                    }
                    out.push(json!({"document_id": d.id, "document": d.title, "date": f.date, "kind": f.kind,
                        "text": f.text, "done": f.done, "days_left": left}));
                }
            }
            out.sort_by(|a, b| a["date"].as_str().cmp(&b["date"].as_str()));
            Ok(pretty(json!({"today": today.format("%Y-%m-%d").to_string(), "deadlines": out})))
        }
        "update_document" => {
            let id = want_id("id")?;
            if !core.lib.doc(id).map(|d| d.visible_to(user)).unwrap_or(false) {
                return Err(format!("Dokument {id} nicht gefunden"));
            }
            let corrs = core.lib.correspondents.clone();
            let types = core.lib.doc_types.clone();
            let tag_names: Vec<String> = core.lib.tags.iter().map(|t| t.name.clone()).collect();
            let fix_tags = |v: Vec<String>| -> Vec<String> { v.iter().map(|t| canonical(&tag_names, t)).collect() };
            let tags = strings(&args["tags"]).map(&fix_tags);
            let add = strings(&args["add_tags"]).map(&fix_tags).unwrap_or_default();
            let remove = strings(&args["remove_tags"]).unwrap_or_default();
            let corr = args["correspondent"].as_str().map(|c| canonical(&corrs, c));
            let typ = args["document_type"].as_str().map(|c| canonical(&types, c));
            for t in tags.iter().flatten().chain(add.iter()) {
                core.lib.ensure_tag(t);
            }
            if let Some(c) = &corr { core.lib.ensure_correspondent(c); }
            if let Some(c) = &typ { core.lib.ensure_doc_type(c); }

            let mut changes: Vec<String> = Vec::new();
            let d = core.lib.doc_mut(id).unwrap();
            let mut set = |label: &str, field: &mut String, new: Option<String>| {
                if let Some(n) = new {
                    if *field != n {
                        changes.push(format!("{label}: „{}“ → „{n}“", field));
                        *field = n;
                    }
                }
            };
            set("Titel", &mut d.title, args["title"].as_str().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()));
            set("Datum", &mut d.created, args["date"].as_str().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()));
            set("Korrespondent", &mut d.correspondent, corr);
            set("Dokumenttyp", &mut d.doc_type, typ);
            set("Notizen", &mut d.notes, args["notes"].as_str().map(|s| s.to_string()));
            if let Some(n) = args["append_note"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                if !d.notes.trim().is_empty() {
                    d.notes.push('\n');
                }
                d.notes.push_str(n);
                changes.push(format!("Notiz ergänzt: „{n}“"));
            }
            let before = d.tags.clone();
            if let Some(t) = tags {
                d.tags = t;
            }
            for t in add {
                if !d.tags.iter().any(|x| x.eq_ignore_ascii_case(&t)) {
                    d.tags.push(t);
                }
            }
            d.tags.retain(|t| !remove.iter().any(|r| r.eq_ignore_ascii_case(t)));
            d.tags.dedup();
            if d.tags != before {
                changes.push(format!("Tags: {} → {}", list_or_none(&before), list_or_none(&d.tags)));
            }
            let title = d.title.clone();
            if changes.is_empty() {
                return Ok(pretty(json!({"ok": true, "changes": [], "document": brief(core.lib.doc(id).unwrap())})));
            }
            let who = caller.label();
            core.log(format!("{who} hat „{title}“ geändert – {}", changes.join("; ")), false);
            core.save();
            core.refile(id);
            let doc = brief(core.lib.doc(id).unwrap());
            Ok(pretty(json!({"ok": true, "changes": changes, "document": doc})))
        }
        "tag_documents" => {
            let ids: Vec<u64> = args["ids"].as_array().map(|a| a.iter().filter_map(|v| v.as_u64()).collect()).unwrap_or_default();
            if ids.is_empty() {
                return Err("Parameter ids fehlt".into());
            }
            let tag_names: Vec<String> = core.lib.tags.iter().map(|t| t.name.clone()).collect();
            let add: Vec<String> = strings(&args["add_tags"]).unwrap_or_default().iter().map(|t| canonical(&tag_names, t)).collect();
            let remove = strings(&args["remove_tags"]).unwrap_or_default();
            for t in &add {
                core.lib.ensure_tag(t);
            }
            let mut changed = Vec::new();
            let mut missing = Vec::new();
            for id in ids {
                let Some(d) = core.lib.doc_mut(id).filter(|d| d.visible_to(user)) else {
                    missing.push(id);
                    continue;
                };
                let before = d.tags.clone();
                for t in &add {
                    if !d.tags.iter().any(|x| x.eq_ignore_ascii_case(t)) {
                        d.tags.push(t.clone());
                    }
                }
                d.tags.retain(|t| !remove.iter().any(|r| r.eq_ignore_ascii_case(t)));
                if d.tags != before {
                    changed.push(id);
                }
            }
            if !changed.is_empty() {
                let who = caller.label();
                let mut what = Vec::new();
                if !add.is_empty() { what.push(format!("+{}", add.join(", +"))); }
                if !remove.is_empty() { what.push(format!("−{}", remove.join(", −"))); }
                core.log(format!("{who} hat Tags bei {} Dokument(en) geändert ({})", changed.len(), what.join(" ")), false);
                core.save();
                for id in &changed {
                    core.refile(*id);
                }
            }
            Ok(pretty(json!({"ok": true, "changed": changed, "not_found": missing})))
        }
        "set_visibility" => {
            let id = want_id("id")?;
            let me = caller.name().to_string();
            let d = core.lib.doc(id).filter(|d| d.visible_to(user)).ok_or(format!("Dokument {id} nicht gefunden"))?;
            if !d.manageable_by(user, caller.admin) {
                return Err("Nur wer das Dokument hochgeladen hat, darf festlegen, wer es sieht.".into());
            }
            let family: Vec<String> = core.settings.users.iter().map(|u| u.name.clone()).collect();
            let vis = s("visibility");
            let shared: Vec<String> = strings(&args["shared_with"])
                .unwrap_or_default()
                .iter()
                .filter_map(|n| family.iter().find(|f| f.eq_ignore_ascii_case(n)).cloned())
                .collect();
            let d = core.lib.doc_mut(id).unwrap();
            match vis.as_str() {
                "privat" => {
                    d.private = true;
                    d.shared_with.clear();
                }
                "geteilt" => {
                    if shared.is_empty() {
                        return Err(format!("Mit wem teilen? Familienmitglieder: {}", family.join(", ")));
                    }
                    d.private = true;
                    d.shared_with = shared.into_iter().filter(|x| !x.eq_ignore_ascii_case(&d.owner)).collect();
                }
                "familie" => {
                    d.private = false;
                    d.shared_with.clear();
                }
                _ => return Err("visibility muss privat, geteilt oder familie sein".into()),
            }
            if d.private && d.owner.is_empty() && !me.is_empty() {
                d.owner = me;
            }
            let (title, v, with) = (d.title.clone(), d.visibility(), d.shared_with.clone());
            let who = caller.label();
            core.log(format!("{who}: „{title}“ ist jetzt {v}"), false);
            core.save();
            Ok(pretty(json!({"ok": true, "visibility": v, "shared_with": with})))
        }
        "create_category" => {
            let n = args["name"].as_str().unwrap_or("").trim().to_string();
            if n.is_empty() {
                return Err("Name fehlt".into());
            }
            match s("kind").as_str() {
                "tag" => core.lib.ensure_tag(&n),
                "correspondent" => core.lib.ensure_correspondent(&n),
                "document_type" => core.lib.ensure_doc_type(&n),
                _ => return Err("kind muss tag, correspondent oder document_type sein".into()),
            }
            core.save();
            Ok(pretty(json!({"ok": true})))
        }
        "reprocess_document" => {
            let id = want_id("id")?;
            let title = core.lib.doc(id).filter(|d| d.visible_to(user)).map(|d| d.title.clone()).ok_or(format!("Dokument {id} nicht gefunden"))?;
            core.process_now(id);
            let who = caller.label();
            core.log(format!("{who} lässt „{title}“ neu verarbeiten"), false);
            Ok(pretty(json!({"ok": true, "note": "Läuft im Hintergrund, dauert meist unter einer Minute."})))
        }
        _ => Err(format!("Unbekanntes Werkzeug: {name}")),
    }
}

fn list_or_none(v: &[String]) -> String {
    if v.is_empty() { "keine".into() } else { v.join(", ") }
}

/// `ablage-server --mcp [--user NAME]`: speaks MCP over stdin/stdout.
pub fn run_stdio(shared: Shared, user: Option<String>) {
    let caller = {
        let core = shared.lock().unwrap();
        match user.as_deref().and_then(|n| core.settings.users.iter().find(|u| u.name.eq_ignore_ascii_case(n))) {
            Some(u) => Caller { user: Some(u.name.clone()), admin: u.admin, read_only: u.reader && !u.admin, via: "MCP".into() },
            None => Caller { user, admin: true, read_only: false, via: "MCP".into() },
        }
    };
    let stdin = std::io::stdin();
    let mut out = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(Value::Array(batch)) => {
                let r: Vec<Value> = batch.iter().filter_map(|m| handle(&shared, m, &caller)).collect();
                if r.is_empty() { None } else { Some(Value::Array(r)) }
            }
            Ok(msg) => handle(&shared, &msg, &caller),
            Err(e) => Some(json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":e.to_string()}})),
        };
        if let Some(r) = reply {
            let _ = writeln!(out, "{}", r);
            let _ = out.flush();
        }
    }
}
