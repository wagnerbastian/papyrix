//! Built-in chat assistant: the configured AI endpoint answers questions about the archive
//! and edits documents, using exactly the MCP tools with the rights of the logged-in person.

use crate::engine::Shared;
use crate::mcp::{self, Caller};
use serde_json::{json, Value};

const MAX_ROUNDS: usize = 8;
const MAX_TOOL_CHARS: usize = 14_000;

fn system_prompt(caller: &Caller, extra: &str) -> String {
    let today = chrono::Local::now().format("%Y-%m-%d (%A)").to_string();
    let who = caller.user.clone().unwrap_or_else(|| "die Familie".into());
    let rights = if caller.read_only {
        "Dieses Konto darf nur lesen. Wenn um Änderungen gebeten wird, erkläre freundlich, dass das nicht geht."
    } else {
        "Du darfst Dokumente bearbeiten (update_document, tag_documents, set_visibility, create_category, reprocess_document). \
         Wenn um eine Änderung gebeten wird, führe sie direkt aus und sag danach knapp, was du geändert hast. \
         Sollen mehr als 15 Dokumente auf einmal geändert werden, nenne zuerst die Liste und frag nach. \
         Löschen kannst du nicht."
    };
    format!(
        "Du bist der Assistent des privaten Dokumentenarchivs „Ablage“. Du sprichst mit {who}. Heute ist {today}.\n\
         Antworte auf Deutsch, kurz und konkret. Suche immer erst mit den Werkzeugen, statt zu raten; lies Dokumente mit get_document, \
         wenn du Beträge, Fristen oder Details brauchst. Nenne Beträge und Daten genau so, wie sie im Dokument stehen.\n\
         Verweise auf Dokumente immer in der Form [#ID] (z. B. [#12]); die Oberfläche macht daraus anklickbare Links.\n\
         Nutze vorhandene Schreibweisen für Tags, Korrespondenten und Typen (list_metadata).\n\
         {rights}\n\
         Du siehst nur Dokumente, die {who} sehen darf.{extra}"
    )
}

fn short(v: &Value, k: &str) -> String {
    match &v[k] {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        o => o.to_string(),
    }
}

/// Human-readable line for the chat bubble, e.g. "Suche: strom".
fn describe(name: &str, args: &Value) -> String {
    match name {
        "search_documents" => {
            let mut parts = vec![];
            for (k, l) in [("query", ""), ("correspondent", "von "), ("tag", "Tag "), ("document_type", "Typ "), ("date_from", "ab "), ("date_to", "bis ")] {
                let s = short(args, k);
                if !s.is_empty() {
                    parts.push(format!("{l}{s}"));
                }
            }
            if parts.is_empty() { "Neueste Dokumente angesehen".into() } else { format!("Gesucht: {}", parts.join(", ")) }
        }
        "get_document" => format!("Dokument [#{}] gelesen", short(args, "id")),
        "list_metadata" => "Kategorien angesehen".into(),
        "list_open_documents" => "Offene Dokumente angesehen".into(),
        "list_deadlines" => "Fristen angesehen".into(),
        "update_document" => format!("Dokument [#{}] geändert", short(args, "id")),
        "tag_documents" => format!("Tags bei {} Dokument(en) geändert", args["ids"].as_array().map(|a| a.len()).unwrap_or(0)),
        "set_visibility" => format!("Sichtbarkeit von [#{}]: {}", short(args, "id"), short(args, "visibility")),
        "create_category" => format!("Angelegt: {}", short(args, "name")),
        "reprocess_document" => format!("Dokument [#{}] neu verarbeiten", short(args, "id")),
        _ => name.to_string(),
    }
}

/// Runs one chat turn. `history` holds the visible conversation ({role, content}).
pub fn run(shared: &Shared, caller: &Caller, history: &Value) -> Result<Value, String> {
    let settings = shared.lock().unwrap().settings.clone();
    if settings.api_key.trim().is_empty() && !settings.base_url.contains("localhost") && !settings.base_url.contains("127.0.0.1") {
        return Err("Es ist noch kein KI-Schlüssel eingetragen (Verwaltung → KI & Texterkennung).".into());
    }
    let extra = if settings.extra_prompt.trim().is_empty() {
        String::new()
    } else {
        format!("\nHinweis der Familie: {}", settings.extra_prompt.trim())
    };
    let mut messages = vec![json!({"role": "system", "content": system_prompt(caller, &extra)})];
    for m in history.as_array().into_iter().flatten().rev().take(20).collect::<Vec<_>>().into_iter().rev() {
        let role = m["role"].as_str().unwrap_or("");
        let content = m["content"].as_str().unwrap_or("").trim();
        if (role == "user" || role == "assistant") && !content.is_empty() {
            messages.push(json!({"role": role, "content": content.chars().take(8000).collect::<String>()}));
        }
    }
    if messages.len() < 2 {
        return Err("Leere Frage".into());
    }
    let tools = crate::ai::as_functions(&mcp::tools_for(caller));
    let mut actions: Vec<Value> = Vec::new();
    let mut changed = false;
    for _ in 0..MAX_ROUNDS {
        let msg = crate::ai::chat_step(&settings, &Value::Array(messages.clone()), &tools)?;
        let calls = msg["tool_calls"].as_array().cloned().unwrap_or_default();
        if calls.is_empty() {
            let reply = msg["content"].as_str().unwrap_or("").trim().to_string();
            return Ok(json!({"reply": reply, "actions": actions, "changed": changed}));
        }
        messages.push(json!({"role": "assistant", "content": msg["content"].as_str().unwrap_or(""), "tool_calls": calls}));
        for c in &calls {
            let name = c["function"]["name"].as_str().unwrap_or("");
            let raw = &c["function"]["arguments"];
            let args: Value = match raw {
                Value::String(s) => serde_json::from_str(s).unwrap_or(json!({})),
                v => v.clone(),
            };
            let result = mcp::call_tool(shared, name, &args, caller);
            let ok = result.is_ok();
            if ok && mcp::is_write_tool(name) {
                changed = true;
            }
            let mut text = match result {
                Ok(t) => t,
                Err(e) => format!("Fehler: {e}"),
            };
            if text.chars().count() > MAX_TOOL_CHARS {
                text = text.chars().take(MAX_TOOL_CHARS).collect::<String>() + "\n… (gekürzt)";
            }
            actions.push(json!({"tool": name, "label": describe(name, &args), "ok": ok, "write": mcp::is_write_tool(name)}));
            messages.push(json!({
                "role": "tool",
                "tool_call_id": c["id"],
                "name": name,
                "content": text
            }));
        }
    }
    Ok(json!({
        "reply": "Ich habe mehrere Schritte gebraucht und hier abgebrochen. Frag gern genauer nach.",
        "actions": actions, "changed": changed
    }))
}
