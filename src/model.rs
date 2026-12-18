//! Data model, settings and on-disk storage of the document library.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum Status {
    /// Waiting to be processed.
    Pending,
    /// Currently being processed (OCR / AI).
    Processing,
    /// Processed and filed.
    Done,
    /// Processing failed.
    Failed(String),
}

impl Default for Status {
    fn default() -> Self {
        Status::Pending
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Document {
    pub id: u64,
    pub title: String,
    pub original_name: String,
    /// Path relative to the storage folder.
    pub file: String,
    pub added: String,
    /// Document date (YYYY-MM-DD) as found in the content.
    pub created: String,
    pub correspondent: String,
    pub doc_type: String,
    pub tags: Vec<String>,
    pub content: String,
    pub summary: String,
    pub notes: String,
    pub status: Status,
    pub hash: String,
    pub size: u64,
    /// Family member who added the document (empty = everyone).
    pub owner: String,
    /// Not visible to the whole family: only the owner and `shared_with`.
    pub private: bool,
    /// Family members a private document is shared with.
    pub shared_with: Vec<String>,
    /// Where it came from, e.g. "E-Mail von …".
    pub source: String,
    /// Due dates found in the document (payment, cancellation, warranty …).
    pub deadlines: Vec<Deadline>,
    /// Earlier versions of this document (newest last).
    pub versions: Vec<Version>,
    /// Documents that look almost the same (possible duplicates).
    pub similar: Vec<u64>,
    /// Similar documents the person said are not duplicates.
    pub not_similar: Vec<u64>,
    /// When it was moved to the trash (only set for documents in the trash).
    pub deleted: String,
    /// After processing, this document becomes the new version of that document (0 = no).
    pub merge_into: u64,
    /// Next processing only refreshes the text (title, tags etc. stay as they are).
    pub keep_meta: bool,
    /// Just uploaded and not processed yet (checked for "unchanged" / "new version" once).
    pub fresh: bool,
    /// File name that was automatically saved as the newest version (shown until confirmed).
    pub auto_merged: String,
    /// Same value for all documents that came out of one ZIP.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub batch: String,
}

/// Text reduced to lowercase words, to compare contents regardless of layout.
pub fn norm_text(text: &str) -> String {
    text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(|w| w.to_lowercase()).collect::<Vec<_>>().join(" ")
}

/// The year a text talks about most (1990–2099), e.g. the year of a tax notice.
pub fn main_year(text: &str) -> Option<u32> {
    let mut count = std::collections::HashMap::new();
    for w in text.split(|c: char| !c.is_ascii_digit()) {
        if w.len() == 4 {
            if let Ok(y) = w.parse::<u32>() {
                if (1990..2100).contains(&y) {
                    *count.entry(y).or_insert(0u32) += 1;
                }
            }
        }
    }
    // dates like 31.12.2024 count too (the split above already catches them)
    count.into_iter().max_by_key(|(y, n)| (*n, *y)).map(|(y, _)| y)
}

/// File name without extension, copy counters and separators: "Mietvertrag (2).pdf" -> "mietvertrag".
pub fn name_key(name: &str) -> String {
    let stem = Path::new(name).file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
    let mut s = stem.replace(['_', '-', '.'], " ");
    loop {
        let t = s.trim_end().to_string();
        let cut = if t.ends_with(')') {
            t.rfind('(').filter(|&i| t[i + 1..t.len() - 1].chars().all(|c| c.is_ascii_digit()) && t.len() - i > 2).map(|i| t[..i].to_string())
        } else {
            ["kopie", "copy"].iter().find_map(|w| t.strip_suffix(w).map(|r| r.to_string()))
        };
        match cut {
            Some(c) if !c.trim().is_empty() => s = c,
            _ => return t.split_whitespace().collect::<Vec<_>>().join(" "),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct Deadline {
    /// YYYY-MM-DD
    pub date: String,
    /// "Zahlung", "Kündigung", "Garantie", "Frist" or "Termin"
    pub kind: String,
    pub text: String,
    pub done: bool,
    /// Found by the AI (replaced when the document is processed again, unless done).
    pub auto: bool,
    /// Family members who already got a reminder.
    pub reminded: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Version {
    /// Path relative to the storage folder.
    pub file: String,
    pub original_name: String,
    pub added: String,
    pub hash: String,
    pub size: u64,
    pub source: String,
}

/// Word 3-grams of a text, used to find near-duplicates.
pub fn shingles(text: &str) -> std::collections::HashSet<u64> {
    use std::hash::{Hash, Hasher};
    let words: Vec<String> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 2)
        .map(|w| w.to_lowercase())
        .collect();
    let mut set = std::collections::HashSet::new();
    for win in words.windows(3) {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        win.hash(&mut h);
        set.insert(h.finish());
    }
    set
}

/// How alike two shingle sets are (0..1).
pub fn jaccard(a: &std::collections::HashSet<u64>, b: &std::collections::HashSet<u64>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count() as f64;
    let union = (a.len() + b.len()) as f64 - inter;
    inter / union
}

impl Document {
    /// Bytes this document takes on disk (with older versions).
    pub fn total_size(&self) -> u64 {
        self.size + self.versions.iter().map(|v| v.size).sum::<u64>()
    }
}

impl Document {
    /// Who may see a document. `None` = local use without accounts (sees everything).
    /// Administrators get no exception: private documents of others stay private.
    pub fn visible_to(&self, user: Option<&str>) -> bool {
        match user {
            None => true,
            Some(u) => {
                self.owner.is_empty()
                    || self.owner.eq_ignore_ascii_case(u)
                    || !self.private
                    || self.shared_with.iter().any(|s| s.eq_ignore_ascii_case(u))
            }
        }
    }

    /// Who may delete a document or change who sees it: only its owner
    /// (documents without owner: administrators).
    pub fn manageable_by(&self, user: Option<&str>, admin: bool) -> bool {
        match user {
            None => true,
            Some(u) => self.owner.eq_ignore_ascii_case(u) || (self.owner.is_empty() && admin),
        }
    }

    /// "nur ich", "geteilt" or "familie"
    pub fn visibility(&self) -> &'static str {
        if !self.private {
            "familie"
        } else if self.shared_with.is_empty() {
            "privat"
        } else {
            "geteilt"
        }
    }
}

impl Document {
    /// File type ending. Older versions cut long file names and could lose the
    /// ending, so the original upload name is the fallback.
    pub fn ext(&self) -> String {
        const KNOWN: &[&str] = &["pdf", "png", "jpg", "jpeg", "webp", "tif", "tiff", "txt", "md", "csv", "eml"];
        let of = |s: &str| Path::new(s).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        let own = of(&self.file);
        if KNOWN.contains(&own.as_str()) {
            return own;
        }
        let orig = of(&self.original_name);
        if KNOWN.contains(&orig.as_str()) {
            return orig;
        }
        own
    }
    pub fn is_pdf(&self) -> bool {
        self.ext() == "pdf"
    }
    pub fn is_image(&self) -> bool {
        matches!(self.ext().as_str(), "png" | "jpg" | "jpeg" | "webp" | "tif" | "tiff")
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Tag {
    pub name: String,
    /// RGB colour.
    pub color: [u8; 3],
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
pub enum MatchMode {
    #[default]
    AnyWord,
    AllWords,
    Phrase,
}

impl MatchMode {
    pub fn label(&self) -> &'static str {
        match self {
            MatchMode::AnyWord => "enthält eines der Wörter",
            MatchMode::AllWords => "enthält alle Wörter",
            MatchMode::Phrase => "enthält genau den Ausdruck",
        }
    }
}

/// A fixed sorting rule that is applied after the AI step (like matching in paperless).
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Rule {
    pub name: String,
    pub enabled: bool,
    pub words: String,
    pub mode: MatchMode,
    pub add_tags: Vec<String>,
    pub correspondent: String,
    pub doc_type: String,
}

impl Rule {
    pub fn matches(&self, text: &str) -> bool {
        if !self.enabled || self.words.trim().is_empty() {
            return false;
        }
        let text = text.to_lowercase();
        let words = self.words.to_lowercase();
        match self.mode {
            MatchMode::Phrase => text.contains(words.trim()),
            MatchMode::AnyWord => words.split_whitespace().any(|w| text.contains(w)),
            MatchMode::AllWords => words.split_whitespace().all(|w| text.contains(w)),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Library {
    pub next_id: u64,
    pub documents: Vec<Document>,
    pub tags: Vec<Tag>,
    pub correspondents: Vec<String>,
    pub doc_types: Vec<String>,
    pub rules: Vec<Rule>,
    /// Deleted documents, kept 30 days.
    pub trash: Vec<Document>,
}

pub const TRASH_DAYS: i64 = 30;

pub const TAG_COLORS: [[u8; 3]; 10] = [
    [46, 125, 80],
    [33, 150, 243],
    [156, 39, 176],
    [230, 126, 34],
    [231, 76, 60],
    [0, 150, 136],
    [121, 85, 72],
    [96, 125, 139],
    [205, 160, 0],
    [233, 30, 99],
];

impl Library {
    /// Bytes of documents a family member owns.
    pub fn used_bytes(&self, user: &str) -> u64 {
        self.documents
            .iter()
            .chain(self.trash.iter())
            .filter(|d| d.owner.eq_ignore_ascii_case(user))
            .map(|d| d.total_size())
            .sum()
    }

    /// Finds documents whose text is almost the same as this one's.
    pub fn find_similar(&self, id: u64) -> Vec<u64> {
        let Some(d) = self.doc(id) else { return vec![] };
        let a = shingles(&d.content);
        if a.len() < 25 {
            return vec![];
        }
        let mut out = vec![];
        for o in self.documents.iter().filter(|o| o.id != id && !d.not_similar.contains(&o.id) && o.merge_into == 0) {
            let b = shingles(&o.content);
            let ratio = a.len().min(b.len()) as f64 / a.len().max(b.len()).max(1) as f64;
            if ratio < 0.6 {
                continue;
            }
            if jaccard(&a, &b) >= 0.7 {
                out.push(o.id);
            }
        }
        out
    }

    /// A document (visible to the same person) whose text is exactly the same: the upload changed nothing.
    pub fn find_unchanged(&self, id: u64) -> Option<u64> {
        let d = self.doc(id)?;
        let viewer = (!d.owner.is_empty()).then_some(d.owner.as_str());
        let t = norm_text(&d.content);
        if t.len() < 40 {
            return None;
        }
        // the document it should become a version of counts first
        let target = (d.merge_into != 0).then_some(d.merge_into);
        self.documents
            .iter()
            .filter(|o| o.id != id && o.merge_into == 0 && o.visible_to(viewer))
            .filter(|o| target.map(|t| t == o.id).unwrap_or(true))
            .find(|o| norm_text(&o.content) == t)
            .map(|o| o.id)
    }

    /// The document a fresh upload is a new version of: same file name, same owner and
    /// clearly related text, but not identical.
    pub fn find_version_target(&self, id: u64) -> Option<u64> {
        let d = self.doc(id)?;
        let key = name_key(&d.original_name);
        if key.chars().filter(|c| c.is_alphanumeric()).count() < 3 {
            return None;
        }
        let a = shingles(&d.content);
        if a.len() < 10 {
            return None;
        }
        let year = main_year(&d.content);
        let mut best: Option<(f64, u64)> = None;
        for o in self.documents.iter() {
            if o.id == id || o.merge_into != 0 || d.not_similar.contains(&o.id) || o.not_similar.contains(&id) || !o.owner.eq_ignore_ascii_case(&d.owner) {
                continue;
            }
            // files that came in together (one ZIP) are different documents
            if !d.batch.is_empty() && o.batch == d.batch {
                continue;
            }
            // "Bescheid 2024" and "Bescheid 2025" are two documents, not two versions
            if let (Some(a), Some(b)) = (year, main_year(&o.content)) {
                if a != b {
                    continue;
                }
            }
            if name_key(&o.original_name) != key && !o.versions.iter().any(|v| name_key(&v.original_name) == key) {
                continue;
            }
            let s = jaccard(&a, &shingles(&o.content));
            if s >= 0.5 && best.map(|(b, _)| s > b).unwrap_or(true) {
                best = Some((s, o.id));
            }
        }
        best.map(|(_, id)| id)
    }

    pub fn file_path(storage: &Path) -> PathBuf {
        storage.join("bibliothek.json")
    }

    pub fn load(storage: &Path) -> Library {
        let p = Self::file_path(storage);
        let mut lib = match std::fs::read_to_string(&p) {
            Ok(s) => serde_json::from_str(&s).unwrap_or_else(|_| Library::starter()),
            Err(_) => return Library::starter(),
        };
        if lib.repair_endings(storage) {
            let _ = lib.save(storage);
        }
        lib
    }

    /// Older versions cut long file names and lost the ".pdf" ending, so the
    /// text recognition sent PDFs as unknown pictures and failed. Gives those
    /// files their ending back and queues the failed ones again.
    fn repair_endings(&mut self, storage: &Path) -> bool {
        let mut changed = false;
        for d in self.documents.iter_mut() {
            let own = Path::new(&d.file).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
            let want = d.ext();
            if !want.is_empty() && own != want {
                let fixed = format!("{}.{want}", d.file);
                let (from, to) = (storage.join(&d.file), storage.join(&fixed));
                if from.is_file() && !to.exists() && std::fs::rename(&from, &to).is_ok() {
                    d.file = fixed;
                    changed = true;
                }
            }
            if let Status::Failed(e) = &d.status {
                if e.contains("Image content must be") || e.contains("application/octet-stream") {
                    d.status = Status::Pending;
                    changed = true;
                }
            }
        }
        changed
    }

    pub fn save(&self, storage: &Path) -> Result<(), String> {
        std::fs::create_dir_all(storage).map_err(|e| e.to_string())?;
        let p = Self::file_path(storage);
        let tmp = p.with_extension("json.tmp");
        let s = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(&tmp, s).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &p).map_err(|e| e.to_string())
    }

    /// An empty library with a few sensible starting categories.
    pub fn starter() -> Library {
        let mut lib = Library { next_id: 1, ..Default::default() };
        for t in ["Rechnung", "Vertrag", "Steuer", "Versicherung", "Gesundheit", "Wichtig"] {
            lib.ensure_tag(t);
        }
        lib.doc_types = ["Rechnung", "Vertrag", "Brief", "Bescheid", "Kontoauszug", "Quittung"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        lib
    }

    pub fn ensure_tag(&mut self, name: &str) {
        let name = name.trim();
        if name.is_empty() || self.tags.iter().any(|t| t.name.eq_ignore_ascii_case(name)) {
            return;
        }
        let color = TAG_COLORS[self.tags.len() % TAG_COLORS.len()];
        self.tags.push(Tag { name: name.to_string(), color });
    }

    pub fn ensure_correspondent(&mut self, name: &str) {
        let name = name.trim();
        if !name.is_empty() && !self.correspondents.iter().any(|c| c.eq_ignore_ascii_case(name)) {
            self.correspondents.push(name.to_string());
            self.correspondents.sort_by_key(|c| c.to_lowercase());
        }
    }

    pub fn ensure_doc_type(&mut self, name: &str) {
        let name = name.trim();
        if !name.is_empty() && !self.doc_types.iter().any(|c| c.eq_ignore_ascii_case(name)) {
            self.doc_types.push(name.to_string());
            self.doc_types.sort_by_key(|c| c.to_lowercase());
        }
    }

    pub fn tag_color(&self, name: &str) -> [u8; 3] {
        self.tags
            .iter()
            .find(|t| t.name.eq_ignore_ascii_case(name))
            .map(|t| t.color)
            .unwrap_or([120, 120, 120])
    }

    pub fn doc(&self, id: u64) -> Option<&Document> {
        self.documents.iter().find(|d| d.id == id)
    }

    pub fn doc_mut(&mut self, id: u64) -> Option<&mut Document> {
        self.documents.iter_mut().find(|d| d.id == id)
    }

    /// Copies (or moves) a file into the storage inbox and registers it as pending.
    /// `viewer` is the person uploading: only their own and shared documents count as "already there".
    pub fn import_file(&mut self, storage: &Path, src: &Path, move_file: bool, viewer: Option<&str>, private: bool) -> Result<u64, String> {
        let bytes = std::fs::read(src).map_err(|e| format!("{}: {e}", src.display()))?;
        let hash = hash_bytes(&bytes);
        let dupe = self
            .documents
            .iter()
            .filter(|d| d.visible_to(viewer))
            .find(|d| d.hash == hash || d.versions.iter().any(|v| v.hash == hash))
            .map(|d| {
                if d.hash == hash {
                    format!("Unverändert – schon vorhanden: „{}“", d.title)
                } else {
                    format!("Unverändert – ist eine ältere Version von „{}“", d.title)
                }
            })
            .or_else(|| {
                self.trash
                    .iter()
                    .filter(|d| d.visible_to(viewer))
                    .find(|d| d.hash == hash)
                    .map(|d| format!("„{}“ liegt im Papierkorb – dort kannst du es wiederherstellen", d.title))
            });
        if let Some(msg) = dupe {
            if move_file {
                let _ = std::fs::remove_file(src);
            }
            return Err(msg);
        }
        let name = src
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "dokument".into());
        let id = self.next_id.max(1);
        self.next_id = id + 1;
        let owner = viewer.unwrap_or_default();
        let preferred = crate::storage::for_owner(owner, &format!("_eingang/{id}_{}", sanitize(&name)));
        let rel = crate::storage::available_path(storage, preferred, "");
        let dest = storage.join(&rel);
        std::fs::create_dir_all(dest.parent().unwrap()).map_err(|e| e.to_string())?;
        std::fs::write(&dest, &bytes).map_err(|e| e.to_string())?;
        if move_file {
            let _ = std::fs::remove_file(src);
        }
        let stem = Path::new(&name)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        self.documents.push(Document {
            id,
            title: stem.replace(['_', '-'], " "),
            original_name: name,
            file: rel,
            added: chrono::Local::now().format("%Y-%m-%d %H:%M").to_string(),
            created: chrono::Local::now().format("%Y-%m-%d").to_string(),
            status: Status::Pending,
            hash,
            size: bytes.len() as u64,
            owner: owner.into(),
            private: private && !owner.is_empty(),
            fresh: true,
            ..Default::default()
        });
        Ok(id)
    }

    /// Moves a document's file to the place given by the filing template.
    pub fn file_document(&mut self, storage: &Path, id: u64, template: &str) -> Result<(), String> {
        let Some(doc) = self.doc(id).cloned() else { return Ok(()) };
        let ext = doc.ext();
        let mut rel = render_template(template, &doc);
        if rel.trim().is_empty() {
            rel = format!("{}", doc.id);
        }
        let preferred = crate::storage::filing_path(&doc.owner, &format!("{rel}.{ext}"));
        let candidate = crate::storage::available_path(storage, preferred, &doc.file);
        if candidate == doc.file {
            return Ok(());
        }
        let from = storage.join(&doc.file);
        let to = storage.join(&candidate);
        if let Some(p) = to.parent() {
            std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
        }
        if std::fs::rename(&from, &to).is_err() {
            std::fs::copy(&from, &to).map_err(|e| e.to_string())?;
            let _ = std::fs::remove_file(&from);
        }
        // Remove now-empty folders left behind.
        crate::storage::remove_empty_dirs(storage, &from);
        if let Some(d) = self.doc_mut(id) {
            d.file = candidate;
        }
        Ok(())
    }
}

pub fn render_template(template: &str, doc: &Document) -> String {
    let or = |s: &str, f: &str| if s.trim().is_empty() { f.to_string() } else { sanitize(s) };
    let date = &doc.created;
    let out = template
        .replace("{korrespondent}", &or(&doc.correspondent, "Unbekannt"))
        .replace("{typ}", &or(&doc.doc_type, "Sonstiges"))
        .replace("{jahr}", &or(date.get(0..4).unwrap_or(""), "ohne-Datum"))
        .replace("{monat}", &or(date.get(5..7).unwrap_or(""), "00"))
        .replace("{datum}", &or(date, "ohne-Datum"))
        .replace("{titel}", &or(&doc.title, "Dokument"))
        .replace("{tag}", &or(doc.tags.first().map(|s| s.as_str()).unwrap_or(""), "ohne-Tag"))
        .replace("{id}", &doc.id.to_string());
    out.split('/')
        .map(|p| sanitize(p).trim_matches(['.', ' ']).to_string())
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("/")
}

pub fn sanitize(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() { '_' } else { c })
        .collect();
    let t = cleaned.trim();
    if t.chars().count() <= 100 {
        return t.to_string();
    }
    // Shorten long names but keep a file ending like ".pdf".
    if let Some(dot) = t.rfind('.') {
        let ext = &t[dot..];
        if (2..=6).contains(&ext.len()) && ext[1..].chars().all(|c| c.is_ascii_alphanumeric()) {
            let stem: String = t[..dot].chars().take(100 - ext.len()).collect();
            return format!("{}{ext}", stem.trim_end());
        }
    }
    t.chars().take(100).collect()
}

pub fn hash_bytes(bytes: &[u8]) -> String {
    // FNV-1a 64 bit, twice with different seeds, enough to spot duplicates.
    let mut a: u64 = 0xcbf29ce484222325;
    let mut b: u64 = 0x84222325cbf29ce4;
    for &x in bytes {
        a ^= x as u64;
        a = a.wrapping_mul(0x100000001b3);
        b ^= x as u64;
        b = b.wrapping_mul(0x1000193_0000_01b3 | 1);
    }
    format!("{a:016x}{b:016x}")
}

// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Default)]
pub enum Provider {
    #[default]
    Mistral,
    OpenAI,
    Ollama,
    Custom,
}

impl Provider {
    pub const ALL: [Provider; 4] = [Provider::Mistral, Provider::OpenAI, Provider::Ollama, Provider::Custom];
    pub fn label(&self) -> &'static str {
        match self {
            Provider::Mistral => "Mistral",
            Provider::OpenAI => "OpenAI",
            Provider::Ollama => "Ollama (lokal)",
            Provider::Custom => "Eigener Endpunkt (OpenAI-kompatibel)",
        }
    }
    pub fn default_url(&self) -> &'static str {
        match self {
            Provider::Mistral => "https://api.mistral.ai/v1",
            Provider::OpenAI => "https://api.openai.com/v1",
            Provider::Ollama => "http://localhost:11434/v1",
            Provider::Custom => "http://localhost:8080/v1",
        }
    }
    pub fn default_model(&self) -> &'static str {
        match self {
            Provider::Mistral => "mistral-small-latest",
            Provider::OpenAI => "gpt-4o-mini",
            Provider::Ollama => "llama3.1",
            Provider::Custom => "",
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Default)]
pub enum OcrMode {
    /// Mistral's dedicated OCR endpoint (/v1/ocr).
    #[default]
    MistralOcr,
    /// Send page images to the chat model (vision).
    VisionChat,
    /// Only local text extraction (pdftotext / tesseract if installed).
    Local,
}

impl OcrMode {
    pub const ALL: [OcrMode; 3] = [OcrMode::MistralOcr, OcrMode::VisionChat, OcrMode::Local];
    pub fn label(&self) -> &'static str {
        match self {
            OcrMode::MistralOcr => "Mistral OCR (eigener OCR-Endpunkt)",
            OcrMode::VisionChat => "Bildfähiges Chat-Modell",
            OcrMode::Local => "Nur lokal (Textebene / Tesseract)",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub storage_dir: String,
    pub inbox_dir: String,
    pub provider: Provider,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub ocr_mode: OcrMode,
    pub ocr_url: String,
    pub ocr_key: String,
    pub ocr_model: String,
    pub vision_model: String,
    /// Model for the chat assistant (empty = same as `model`).
    pub chat_model: String,
    pub prefer_text_layer: bool,
    pub ai_enabled: bool,
    pub auto_process: bool,
    pub allow_new_tags: bool,
    pub allow_new_correspondents: bool,
    pub filing_enabled: bool,
    pub filing_template: String,
    pub language: String,
    pub extra_prompt: String,
    /// Address the web server listens on, e.g. 0.0.0.0:8800.
    pub server_addr: String,
    /// Access token for web interface, API and MCP over HTTP (empty = no protection).
    pub server_token: String,
    /// Family members who may log into the web interface.
    pub users: Vec<User>,
    pub mail_enabled: bool,
    pub mail_host: String,
    pub mail_port: u16,
    pub mail_user: String,
    pub mail_pass: String,
    pub mail_folder: String,
    pub mail_interval_min: u64,
    /// Owner for mail attachments without a unique sender-to-account match.
    pub mail_owner: String,
    /// New documents of a family member are private (only visible to them).
    pub default_private: bool,
    /// Storage per person in MB when the person has no own limit.
    pub default_quota_mb: u64,
    /// Nightly backup of the whole archive.
    pub backup_enabled: bool,
    /// "nas" (Synology/NAS over rsync with user and password) or "ordner" (a folder on the server).
    pub backup_mode: String,
    pub backup_host: String,
    /// Shared folder on the NAS.
    pub backup_share: String,
    /// Subfolder inside the shared folder (never empty, so nothing else there is touched).
    pub backup_path: String,
    pub backup_user: String,
    pub backup_pass: String,
    /// Target folder for mode "ordner" (e.g. a mounted share or USB disk).
    pub backup_dir: String,
    /// Hour of the day (0–23) for the nightly backup.
    pub backup_hour: u32,
    /// Address under which people reach the server (e.g. https://ablage.example.de); empty = from the request.
    pub public_url: String,
    /// Single sign-on with an OpenID Connect provider.
    pub sso_enabled: bool,
    /// Issuer URL or the full .well-known/openid-configuration address.
    pub sso_issuer: String,
    pub sso_client_id: String,
    pub sso_client_secret: String,
    pub sso_scopes: String,
    /// Text on the login button.
    pub sso_label: String,
    /// Create an account automatically on the first SSO login.
    pub sso_auto_create: bool,
    /// Members of this group become administrators (empty = admins stay local).
    pub sso_admin_group: String,
    /// While SSO is on, only administrators may log in with a password.
    pub sso_local_admins_only: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct User {
    pub name: String,
    pub salt: String,
    pub pass_hash: String,
    pub admin: bool,
    /// May only look at documents (no upload, no changes).
    pub reader: bool,
    /// Storage limit in MB; 0 = the default from the settings.
    pub quota_mb: u64,
    /// Personal key for MCP clients and scripts.
    pub api_token: String,
    /// Subject id at the SSO provider (empty = local account).
    pub sso_sub: String,
    pub email: String,
    /// Push address for reminders (ntfy topic URL), empty = no reminders.
    pub notify_url: String,
    /// Remind this many days before a due date (0 = 7).
    pub remind_days: u32,
    /// Details from the SSO provider, refreshed at every sign-in.
    pub given_name: String,
    pub family_name: String,
    pub display_name: String,
    pub picture: String,
    pub groups: Vec<String>,
    /// All other details the provider shares (claim name → value).
    pub profile: std::collections::BTreeMap<String, String>,
    /// Filled in by the server when it reports users (not stored).
    #[serde(skip_serializing)]
    pub used_bytes: u64,
}

impl User {
    pub fn new(name: &str, password: &str, admin: bool) -> User {
        let salt = random_token(12);
        User {
            name: name.trim().to_string(),
            pass_hash: hash_password(&salt, password),
            salt,
            admin,
            api_token: random_token(24),
            ..Default::default()
        }
    }
    /// The name to show: full name from the provider, else first + last name, else the account name.
    pub fn shown_name(&self) -> String {
        let full = format!("{} {}", self.given_name.trim(), self.family_name.trim()).trim().to_string();
        [self.display_name.trim().to_string(), full].into_iter().find(|s| !s.is_empty()).unwrap_or_else(|| self.name.clone())
    }
    /// Takes over what the SSO provider tells about the person (an empty mail never replaces the stored one).
    pub fn apply_identity(&mut self, id: &crate::sso::Identity) {
        if !id.email.is_empty() {
            self.email = id.email.clone();
        }
        self.given_name = id.given_name.clone();
        self.family_name = id.family_name.clone();
        self.display_name = id.display_name.clone();
        self.picture = id.picture.clone();
        self.groups = id.groups.clone();
        self.profile = id.profile.clone();
    }
    pub fn set_password(&mut self, password: &str) {
        self.salt = random_token(12);
        self.pass_hash = hash_password(&self.salt, password);
    }
    pub fn quota_bytes(&self, default_mb: u64) -> u64 {
        let mb = if self.quota_mb == 0 { default_mb } else { self.quota_mb };
        mb.saturating_mul(1024 * 1024)
    }
    pub fn check(&self, password: &str) -> bool {
        hash_password(&self.salt, password) == self.pass_hash
    }
}

pub fn hash_password(salt: &str, password: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::digest(format!("{salt}:{password}").as_bytes()).to_vec();
    for _ in 0..50_000 {
        let mut d = Sha256::new();
        d.update(&h);
        d.update(salt.as_bytes());
        h = d.finalize().to_vec();
    }
    h.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn random_token(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    if getrandom::fill(&mut buf).is_err() {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
        for (i, b) in buf.iter_mut().enumerate() {
            *b = ((t >> ((i % 16) * 8)) as u8) ^ (i as u8).wrapping_mul(31);
        }
    }
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

impl Default for Settings {
    fn default() -> Self {
        let storage = dirs::document_dir()
            .unwrap_or_else(|| dirs::home_dir().unwrap_or_default())
            .join("Ablage");
        Settings {
            storage_dir: storage.to_string_lossy().to_string(),
            inbox_dir: String::new(),
            provider: Provider::Mistral,
            base_url: Provider::Mistral.default_url().into(),
            api_key: String::new(),
            model: Provider::Mistral.default_model().into(),
            ocr_mode: OcrMode::MistralOcr,
            ocr_url: Provider::Mistral.default_url().into(),
            ocr_key: String::new(),
            ocr_model: "mistral-ocr-latest".into(),
            vision_model: "pixtral-12b-latest".into(),
            chat_model: String::new(),
            prefer_text_layer: true,
            ai_enabled: true,
            auto_process: true,
            allow_new_tags: true,
            allow_new_correspondents: true,
            filing_enabled: true,
            filing_template: "{korrespondent}/{jahr}/{datum} {titel}".into(),
            language: "Deutsch".into(),
            extra_prompt: String::new(),
            server_addr: "0.0.0.0:8800".into(),
            server_token: String::new(),
            users: vec![],
            mail_enabled: false,
            mail_host: String::new(),
            mail_port: 993,
            mail_user: String::new(),
            mail_pass: String::new(),
            mail_folder: "INBOX".into(),
            mail_interval_min: 10,
            mail_owner: String::new(),
            default_private: true,
            default_quota_mb: 5120,
            backup_enabled: false,
            backup_mode: "nas".into(),
            backup_host: String::new(),
            backup_share: String::new(),
            backup_path: "Ablage-Sicherung".into(),
            backup_user: String::new(),
            backup_pass: String::new(),
            backup_dir: String::new(),
            backup_hour: 2,
            public_url: String::new(),
            sso_enabled: false,
            sso_issuer: String::new(),
            sso_client_id: String::new(),
            sso_client_secret: String::new(),
            sso_scopes: "openid profile email".into(),
            sso_label: "Mit SSO anmelden".into(),
            sso_auto_create: true,
            sso_admin_group: String::new(),
            sso_local_admins_only: true,
        }
    }
}

impl Settings {
    pub fn config_path() -> PathBuf {
        if let Ok(p) = std::env::var("ABLAGE_CONFIG") {
            return PathBuf::from(p);
        }
        dirs::config_dir().unwrap_or_default().join("ablage").join("einstellungen.json")
    }
    pub fn load() -> Settings {
        std::fs::read_to_string(Self::config_path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }
    pub fn save(&self) -> Result<(), String> {
        let p = Self::config_path();
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
        }
        std::fs::write(&p, serde_json::to_string_pretty(self).unwrap()).map_err(|e| e.to_string())?;
        // API keys and passwords live here: only the owner may read the file.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }
    pub fn storage(&self) -> PathBuf {
        PathBuf::from(&self.storage_dir)
    }
    /// Key for the OCR endpoint, falls back to the chat key.
    pub fn effective_ocr_key(&self) -> &str {
        if self.ocr_key.trim().is_empty() { &self.api_key } else { &self.ocr_key }
    }
}

/// Simple full text search with a score; empty query matches everything.
pub fn search_score(doc: &Document, query: &str) -> Option<u32> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Some(1);
    }
    let title = doc.title.to_lowercase();
    let content = doc.content.to_lowercase();
    let meta = format!(
        "{} {} {} {} {}",
        doc.correspondent.to_lowercase(),
        doc.doc_type.to_lowercase(),
        doc.tags.join(" ").to_lowercase(),
        doc.notes.to_lowercase(),
        doc.original_name.to_lowercase()
    );
    let mut score = 0u32;
    for w in q.split_whitespace() {
        let mut s = 0;
        if title.contains(w) {
            s += 10;
        }
        if meta.contains(w) {
            s += 6;
        }
        let c = content.matches(w).count() as u32;
        s += c.min(20);
        if s == 0 {
            return None;
        }
        score += s;
    }
    Some(score)
}

/// A short excerpt of the content around the first match.
pub fn snippet(content: &str, query: &str, len: usize) -> String {
    let flat: String = content.split_whitespace().collect::<Vec<_>>().join(" ");
    let lower = flat.to_lowercase();
    let first = query
        .split_whitespace()
        .filter_map(|w| lower.find(&w.to_lowercase()))
        .min()
        .unwrap_or(0);
    let chars: Vec<char> = flat.chars().collect();
    let byte_to_char = flat[..first.min(flat.len())].chars().count();
    let start = byte_to_char.saturating_sub(len / 3);
    let end = (start + len).min(chars.len());
    let mut s: String = chars[start..end].iter().collect();
    if start > 0 {
        s = format!("…{s}");
    }
    if end < chars.len() {
        s.push('…');
    }
    s
}

#[cfg(test)]
mod ending_tests {
    use super::*;

    #[test]
    fn long_names_keep_their_ending() {
        let name = "34_2025-03-31 Amazon EU S._ r.l._ Niederlassung Deutschland Amazon Rechnung f_r Dell Monitor P2425HE.pdf";
        let s = sanitize(&format!("12_{name}"));
        assert!(s.ends_with(".pdf"), "{s}");
        assert!(s.chars().count() <= 100);
    }

    #[test]
    fn cut_file_falls_back_to_original_name() {
        let d = Document { file: "_eingang/1_abc r.l._ Niederlassung P2425H".into(), original_name: "x.pdf".into(), ..Default::default() };
        assert!(d.is_pdf());
    }

    #[test]
    fn broken_files_are_repaired_and_queued() {
        let dir = std::env::temp_dir().join(format!("ablage-endtest-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("_eingang")).unwrap();
        std::fs::write(dir.join("_eingang/1_abc r.l._ Nieder"), b"%PDF-1.7").unwrap();
        let mut lib = Library::default();
        lib.documents.push(Document {
            id: 1,
            file: "_eingang/1_abc r.l._ Nieder".into(),
            original_name: "abc r.l._ Niederlassung.pdf".into(),
            status: Status::Failed("Texterkennung: HTTP 422: Image content must be a URL ... data:application/octet-stream".into()),
            ..Default::default()
        });
        assert!(lib.repair_endings(&dir));
        assert_eq!(lib.documents[0].file, "_eingang/1_abc r.l._ Nieder.pdf");
        assert!(dir.join("_eingang/1_abc r.l._ Nieder.pdf").is_file());
        assert_eq!(lib.documents[0].status, Status::Pending);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pdf_is_recognised_by_content() {
        assert_eq!(crate::ai::sniff_mime(b"%PDF-1.7\n"), Some("application/pdf"));
        assert_eq!(crate::ai::sniff_mime(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("image/jpeg"));
    }
}
