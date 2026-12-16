//! Talking to the selectable AI endpoint: OCR and classification.

use crate::model::{OcrMode, Settings};
use base64::Engine as _;
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout(Duration::from_secs(300))
        .build()
}

fn join_url(base: &str, path: &str) -> String {
    format!("{}/{}", base.trim_end_matches('/'), path.trim_start_matches('/'))
}

fn post_json(url: &str, key: &str, body: &Value) -> Result<Value, String> {
    let mut req = agent().post(url).set("Content-Type", "application/json");
    if !key.trim().is_empty() {
        req = req.set("Authorization", &format!("Bearer {}", key.trim()));
    }
    match req.send_json(body.clone()) {
        Ok(resp) => resp.into_json::<Value>().map_err(|e| format!("Antwort unlesbar: {e}")),
        Err(ureq::Error::Status(code, resp)) => {
            let text = resp.into_string().unwrap_or_default();
            Err(format!("HTTP {code}: {}", text.chars().take(300).collect::<String>()))
        }
        Err(e) => Err(format!("Verbindung fehlgeschlagen: {e}")),
    }
}

/// Checks that the endpoint answers and the key is accepted.
pub fn test_connection(base_url: &str, key: &str) -> Result<String, String> {
    let mut req = agent().get(&join_url(base_url, "models"));
    if !key.trim().is_empty() {
        req = req.set("Authorization", &format!("Bearer {}", key.trim()));
    }
    match req.call() {
        Ok(resp) => {
            let v: Value = resp.into_json().unwrap_or(Value::Null);
            let n = v["data"].as_array().map(|a| a.len()).unwrap_or(0);
            Ok(format!("Verbunden – {n} Modelle verfügbar"))
        }
        Err(ureq::Error::Status(code, _)) => Err(format!("Endpunkt antwortet mit HTTP {code} (Schlüssel prüfen)")),
        Err(e) => Err(format!("Keine Verbindung: {e}")),
    }
}

pub fn chat(settings: &Settings, model: &str, messages: Value, json_mode: bool) -> Result<String, String> {
    let url = join_url(&settings.base_url, "chat/completions");
    let mut body = json!({ "model": model, "messages": messages, "temperature": 0.1 });
    if json_mode {
        body["response_format"] = json!({ "type": "json_object" });
    }
    let v = match post_json(&url, &settings.api_key, &body) {
        Ok(v) => v,
        Err(e) if json_mode && e.starts_with("HTTP 4") => {
            // Some servers don't support response_format; try once more without it.
            body.as_object_mut().unwrap().remove("response_format");
            post_json(&url, &settings.api_key, &body)?
        }
        Err(e) => return Err(e),
    };
    v["choices"][0]["message"]["content"]
        .as_str()
        .map(|s| s.to_string())
        .ok_or_else(|| "Leere Antwort vom Modell".to_string())
}

/// One step of a tool-using chat: returns the assistant message (may contain `tool_calls`).
pub fn chat_step(settings: &Settings, messages: &Value, tools: &Value) -> Result<Value, String> {
    let model = if settings.chat_model.trim().is_empty() { settings.model.trim() } else { settings.chat_model.trim() };
    let url = join_url(&settings.base_url, "chat/completions");
    let body = json!({ "model": model, "messages": messages, "tools": tools, "tool_choice": "auto", "temperature": 0.2 });
    let v = post_json(&url, &settings.api_key, &body)?;
    let msg = v["choices"][0]["message"].clone();
    if msg.is_null() {
        return Err("Leere Antwort vom Modell".into());
    }
    Ok(msg)
}

/// Turns MCP tool descriptions into the function format of chat APIs.
pub fn as_functions(mcp_tools: &[Value]) -> Value {
    Value::Array(
        mcp_tools
            .iter()
            .map(|t| {
                json!({"type": "function", "function": {
                    "name": t["name"], "description": t["description"], "parameters": t["inputSchema"]
                }})
            })
            .collect(),
    )
}

/// Recognises the file type from its first bytes (the name can be wrong or cut).
pub fn sniff_mime(head: &[u8]) -> Option<&'static str> {
    if head.starts_with(b"%PDF") {
        Some("application/pdf")
    } else if head.starts_with(&[0x89, b'P', b'N', b'G']) {
        Some("image/png")
    } else if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if head.len() >= 12 && &head[0..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        Some("image/webp")
    } else if head.starts_with(b"II*\0") || head.starts_with(b"MM\0*") {
        Some("image/tiff")
    } else if head.starts_with(b"GIF8") {
        Some("image/gif")
    } else {
        None
    }
}

fn mime_by_name(ext: &str) -> &'static str {
    match ext {
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "tif" | "tiff" => "image/tiff",
        _ => "application/octet-stream",
    }
}

fn file_mime(path: &Path) -> &'static str {
    let mut head = [0u8; 16];
    let n = std::fs::File::open(path)
        .and_then(|mut f| std::io::Read::read(&mut f, &mut head))
        .unwrap_or(0);
    sniff_mime(&head[..n]).unwrap_or_else(|| {
        mime_by_name(&path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default())
    })
}

fn data_url_as(path: &Path, mime: &str) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    Ok(format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes)))
}

fn data_url(path: &Path) -> Result<String, String> {
    data_url_as(path, file_mime(path))
}

pub fn has_tool(name: &str) -> bool {
    Command::new(name).arg("-v").output().is_ok()
}

fn pdf_text_layer(path: &Path) -> Option<String> {
    let out = Command::new("pdftotext").arg("-layout").arg(path).arg("-").output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).to_string())
}

fn useful(text: &str) -> bool {
    text.chars().filter(|c| c.is_alphanumeric()).count() > 80
}

/// Extracts the text of a document. Returns the text and a short note how.
pub fn extract_text(settings: &Settings, path: &Path, progress: &dyn Fn(&str)) -> Result<(String, String), String> {
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    if matches!(ext.as_str(), "txt" | "md" | "csv" | "eml") {
        let t = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        return Ok((t, "Textdatei".into()));
    }
    let mime = file_mime(path);
    let is_pdf = mime == "application/pdf";
    if !is_pdf && !mime.starts_with("image/") {
        return Err("Dateityp nicht erkannt – weder PDF noch Bild".into());
    }
    let mut layer = None;
    if is_pdf {
        progress("Lese Textebene der PDF");
        layer = pdf_text_layer(path);
        if settings.prefer_text_layer {
            if let Some(t) = &layer {
                if useful(t) {
                    return Ok((t.clone(), "Textebene der PDF".into()));
                }
            }
        }
    }
    match settings.ocr_mode {
        OcrMode::MistralOcr => {
            progress("Texterkennung über OCR-Endpunkt");
            let doc = if is_pdf {
                json!({ "type": "document_url", "document_url": data_url_as(path, mime)? })
            } else {
                json!({ "type": "image_url", "image_url": data_url_as(path, mime)? })
            };
            let body = json!({ "model": settings.ocr_model, "document": doc });
            let v = post_json(&join_url(&settings.ocr_url, "ocr"), settings.effective_ocr_key(), &body)?;
            let pages = v["pages"].as_array().cloned().unwrap_or_default();
            let text = pages
                .iter()
                .filter_map(|p| p["markdown"].as_str())
                .collect::<Vec<_>>()
                .join("\n\n");
            if text.trim().is_empty() {
                return Err("OCR lieferte keinen Text".into());
            }
            Ok((text, format!("OCR ({})", settings.ocr_model)))
        }
        OcrMode::VisionChat => {
            progress("Texterkennung über Bildmodell");
            let mut images = vec![];
            let tmp = std::env::temp_dir().join(format!("ablage-ocr-{}", std::process::id()));
            if is_pdf {
                let _ = std::fs::create_dir_all(&tmp);
                let prefix = tmp.join("seite");
                let ok = Command::new("pdftoppm")
                    .args(["-r", "130", "-png", "-l", "6"])
                    .arg(path)
                    .arg(&prefix)
                    .status()
                    .map(|s| s.success())
                    .unwrap_or(false);
                if !ok {
                    return Err("PDF-Seiten konnten nicht in Bilder umgewandelt werden (pdftoppm fehlt?)".into());
                }
                let mut files: Vec<_> = std::fs::read_dir(&tmp)
                    .map_err(|e| e.to_string())?
                    .flatten()
                    .map(|e| e.path())
                    .collect();
                files.sort();
                for f in files {
                    images.push(data_url(&f)?);
                }
                let _ = std::fs::remove_dir_all(&tmp);
            } else {
                images.push(data_url(path)?);
            }
            let mut content = vec![json!({"type":"text","text":
                "Transkribiere den vollständigen Text dieses Dokuments originalgetreu. Gib nur den Text aus, ohne Kommentar."})];
            for i in images {
                content.push(json!({"type":"image_url","image_url": {"url": i}}));
            }
            let text = chat(settings, &settings.vision_model, json!([{"role":"user","content":content}]), false)?;
            Ok((text, format!("Bildmodell ({})", settings.vision_model)))
        }
        OcrMode::Local => {
            if is_pdf {
                return layer
                    .filter(|t| !t.trim().is_empty())
                    .map(|t| (t, "Textebene der PDF".to_string()))
                    .ok_or_else(|| "PDF hat keine Textebene – für Scans bitte OCR-Endpunkt wählen".into());
            }
            progress("Lokale Texterkennung (Tesseract)");
            let out = Command::new("tesseract")
                .arg(path)
                .arg("stdout")
                .args(["-l", "deu+eng"])
                .output()
                .map_err(|_| "Tesseract ist nicht installiert – bitte OCR-Endpunkt wählen".to_string())?;
            Ok((String::from_utf8_lossy(&out.stdout).to_string(), "Tesseract (lokal)".into()))
        }
    }
}

#[derive(Debug, Default, Deserialize, Clone)]
#[serde(default)]
pub struct Classification {
    pub title: String,
    pub created: String,
    pub correspondent: String,
    pub document_type: String,
    pub tags: Vec<String>,
    pub summary: String,
    pub deadlines: Vec<FoundDeadline>,
}

#[derive(Debug, Default, Deserialize, Clone)]
#[serde(default)]
pub struct FoundDeadline {
    pub date: String,
    pub kind: String,
    pub text: String,
}

pub const DEADLINE_KINDS: [&str; 5] = ["Zahlung", "Kündigung", "Garantie", "Frist", "Termin"];

pub struct Known<'a> {
    pub tags: &'a [String],
    pub correspondents: &'a [String],
    pub doc_types: &'a [String],
}

pub fn classify(settings: &Settings, text: &str, known: &Known) -> Result<Classification, String> {
    let excerpt: String = text.chars().take(14000).collect();
    let tags_rule = if settings.allow_new_tags {
        "Bevorzuge vorhandene Tags; neue Tags nur, wenn keiner passt (kurz, ein bis zwei Wörter)."
    } else {
        "Verwende ausschließlich vorhandene Tags."
    };
    let corr_rule = if settings.allow_new_correspondents {
        "Verwende einen vorhandenen Korrespondenten, wenn er passt, sonst den Absender in kurzer Form (z. B. Firmenname ohne Rechtsform)."
    } else {
        "Verwende ausschließlich vorhandene Korrespondenten oder einen leeren String."
    };
    let system = format!(
        "Du bist ein sorgfältiges Dokumentenarchiv-System. Analysiere den Text eines Dokuments und antworte NUR mit JSON:\n\
{{\"title\": string, \"created\": \"YYYY-MM-DD\", \"correspondent\": string, \"document_type\": string, \"tags\": [string], \"summary\": string, \
\"deadlines\": [{{\"date\": \"YYYY-MM-DD\", \"kind\": string, \"text\": string}}]}}\n\
- title: kurzer, aussagekräftiger Titel auf {lang} (max. 8 Wörter, ohne Datum).\n\
- created: das Datum des Dokuments (Briefdatum, Rechnungsdatum), leer wenn unbekannt.\n\
- correspondent: Absender/Aussteller. {corr_rule}\n\
- document_type: eine der Arten {types:?} oder eine passende neue Art.\n\
- tags: 1 bis 4 Tags. {tags_rule} Vorhandene Tags: {tags:?}\n\
- summary: ein bis zwei Sätze Zusammenfassung auf {lang} mit wichtigen Beträgen, Fristen und Nummern.\n\
- deadlines: Termine, die man im Blick behalten muss, jeweils mit konkretem Datum. kind ist genau eines von: \
\"Zahlung\" (Fälligkeit einer Zahlung), \"Kündigung\" (letzter Kündigungstag oder Vertragsende), \"Garantie\" (Ende von Garantie/Gewährleistung), \
\"Frist\" (Einspruchs-, Antwort- oder Abgabefrist), \"Termin\" (Arzt-, Behörden- oder sonstiger Termin). text: kurze Beschreibung mit Betrag \
oder Nummer (max. 10 Wörter). Errechne das Datum, wenn es relativ angegeben ist (z. B. „zahlbar innerhalb von 14 Tagen ab Rechnungsdatum“). \
Keine Daten aus der Vergangenheit des Dokuments (Leistungszeitraum, Briefdatum). Leeres Array, wenn es keine gibt.\n\
Vorhandene Korrespondenten: {corrs:?}\n{extra}",
        lang = settings.language,
        types = known.doc_types,
        tags = known.tags,
        corrs = known.correspondents,
        extra = settings.extra_prompt,
    );
    let messages = json!([
        {"role": "system", "content": system},
        {"role": "user", "content": format!("Dokumenttext:\n\"\"\"\n{excerpt}\n\"\"\"")}
    ]);
    let answer = chat(settings, &settings.model, messages, true)?;
    let start = answer.find('{').ok_or("Modell lieferte kein JSON")?;
    let end = answer.rfind('}').ok_or("Modell lieferte kein JSON")?;
    let mut c: Classification =
        serde_json::from_str(&answer[start..=end]).map_err(|e| format!("JSON der KI unlesbar: {e}"))?;
    // Normalise to existing spellings.
    let pick = |v: &str, list: &[String]| {
        list.iter().find(|x| x.eq_ignore_ascii_case(v.trim())).cloned().unwrap_or_else(|| v.trim().to_string())
    };
    c.correspondent = pick(&c.correspondent, known.correspondents);
    c.document_type = pick(&c.document_type, known.doc_types);
    c.tags = c.tags.iter().map(|t| pick(t, known.tags)).filter(|t| !t.is_empty()).collect();
    if !settings.allow_new_tags {
        c.tags.retain(|t| known.tags.contains(t));
    }
    if !settings.allow_new_correspondents && !known.correspondents.contains(&c.correspondent) {
        c.correspondent.clear();
    }
    if chrono::NaiveDate::parse_from_str(&c.created, "%Y-%m-%d").is_err() {
        c.created.clear();
    }
    c.deadlines.retain(|d| chrono::NaiveDate::parse_from_str(d.date.trim(), "%Y-%m-%d").is_ok());
    for d in c.deadlines.iter_mut() {
        d.date = d.date.trim().to_string();
        d.kind = DEADLINE_KINDS
            .iter()
            .find(|k| k.eq_ignore_ascii_case(d.kind.trim()))
            .map(|k| k.to_string())
            .unwrap_or_else(|| "Frist".into());
        d.text = d.text.trim().chars().take(120).collect();
    }
    c.deadlines.truncate(6);
    Ok(c)
}
