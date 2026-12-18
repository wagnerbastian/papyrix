//! Shared state and the background worker (inbox polling, OCR, AI, filing).
//! Used by the desktop window, the web server and the MCP server alike.

use crate::ai;
use crate::model::{Document, Library, Settings, Status};
use crate::storage::{available_path, for_owner, move_file, remove_empty_dirs};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

pub type Shared = Arc<Mutex<Core>>;

#[derive(Clone)]
pub struct LogLine {
    pub time: String,
    pub text: String,
    pub error: bool,
}

pub struct Core {
    pub settings: Settings,
    pub lib: Library,
    lib_mtime: Option<SystemTime>,
    pub log: VecDeque<LogLine>,
    /// Document currently processed and what is happening.
    pub busy: Option<(u64, String)>,
    /// Documents the person asked to process now (also when auto processing is off).
    pub queue: VecDeque<u64>,
    pub paused: bool,
    pub repaint: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Changes the library file had to apply (incremented on every change).
    pub generation: u64,
    /// Version of the library content; clients use it to fetch only when something changed.
    pub lib_version: u64,
    /// Set when this program is a client of an Ablage server.
    pub remote: Option<crate::remote::Remote>,
    /// The window has unsaved edits (the client then doesn't overwrite them with server data).
    pub editing: bool,
    /// Set when the window switches away from this core: background threads end.
    pub stopped: bool,
}

impl Core {
    pub fn new(settings: Settings) -> Core {
        let storage = settings.storage();
        let lib = Library::load(&storage);
        let lib_mtime = mtime(&Library::file_path(&storage));
        let mut core = Core {
            settings,
            lib,
            lib_mtime,
            log: VecDeque::new(),
            busy: None,
            queue: VecDeque::new(),
            paused: false,
            repaint: None,
            generation: 0,
            lib_version: 1,
            remote: None,
            editing: false,
            stopped: false,
        };
        core.persist_library(false);
        core
    }

    /// A core that mirrors an Ablage server instead of a local folder.
    pub fn new_remote(remote: crate::remote::Remote) -> Core {
        Core {
            settings: Settings::default(),
            lib: Library::default(),
            lib_mtime: None,
            log: VecDeque::new(),
            busy: None,
            queue: VecDeque::new(),
            paused: false,
            repaint: None,
            generation: 0,
            lib_version: 0,
            remote: Some(remote),
            editing: false,
            stopped: false,
        }
    }

    pub fn is_remote(&self) -> bool {
        self.remote.is_some()
    }

    /// Saves the settings: locally, or on the server when connected.
    pub fn save_settings(&mut self) -> Result<(), String> {
        if let Some(r) = &mut self.remote {
            let v = serde_json::to_value(&self.settings).map_err(|e| e.to_string())?;
            r.ops.push_back(crate::remote::Op::PutSettings(v));
            return Ok(());
        }
        self.settings.save()
    }

    pub fn shared(self) -> Shared {
        Arc::new(Mutex::new(self))
    }

    pub fn storage(&self) -> PathBuf {
        self.settings.storage()
    }

    pub fn log(&mut self, text: impl Into<String>, error: bool) {
        let text = text.into();
        if error {
            eprintln!("[ablage] {text}");
        }
        self.log.push_front(LogLine { time: chrono::Local::now().format("%H:%M:%S").to_string(), text, error });
        self.log.truncate(300);
        self.poke();
    }

    pub fn poke(&mut self) {
        self.generation += 1;
        if let Some(r) = &self.repaint {
            r();
        }
    }

    pub fn save(&mut self) {
        if let Some(r) = &mut self.remote {
            // send what changed to the server
            let ops = crate::remote::diff_ops(&r.snapshot, &self.lib);
            r.ops.extend(ops);
            r.snapshot = self.lib.clone();
            self.poke();
            return;
        }
        self.persist_library(true);
        self.lib_version += 1;
        self.poke();
    }

    fn persist_library(&mut self, force: bool) {
        let storage = self.storage();
        let busy = self.busy.as_ref().map(|(id, _)| *id);
        let (saved, errors) = crate::storage::save_library(&mut self.lib, &storage, busy, force);
        match saved {
            Ok(true) => self.lib_mtime = mtime(&Library::file_path(&storage)),
            Ok(false) => {}
            Err(e) => self.log(format!("Speichern fehlgeschlagen: {e}"), true),
        }
        for error in errors {
            self.log(error, true);
        }
    }

    /// Picks up changes another instance (server, MCP, second PC) wrote.
    pub fn reload_if_changed(&mut self) -> bool {
        if self.remote.is_some() {
            return false;
        }
        let p = Library::file_path(&self.storage());
        let m = mtime(&p);
        if m.is_some() && m != self.lib_mtime {
            self.lib = Library::load(&self.storage());
            self.lib_mtime = m;
            self.lib_version += 1;
            self.poke();
            return true;
        }
        false
    }

    pub fn switch_storage(&mut self, dir: &str) {
        self.settings.storage_dir = dir.to_string();
        self.lib = Library::load(&self.storage());
        self.lib_mtime = mtime(&Library::file_path(&self.storage()));
        self.persist_library(false);
        let _ = self.settings.save();
        self.log(format!("Ablage-Ordner: {dir}"), false);
    }

    pub fn import(&mut self, path: &Path, move_file: bool) -> Result<u64, String> {
        self.import_as(path, move_file, None)
    }

    /// Imports files, folders (with all sub folders) and ZIP archives.
    /// Returns the new document ids and, per left-out file, the reason.
    pub fn import_many(&mut self, path: &Path, move_file: bool) -> (Vec<u64>, Vec<(String, String)>) {
        let mut ids = vec![];
        let mut skipped = vec![];
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        if path.is_dir() {
            let mut files = vec![];
            walk_files(path, &mut files);
            for f in files {
                let (i, s) = self.import_many(&f, move_file);
                ids.extend(i);
                skipped.extend(s);
            }
        } else if crate::zip::is_zip_name(&name) && self.remote.is_none() {
            let tmp = self.storage().join("_upload").join(format!("zip{}", chrono::Local::now().format("%H%M%S%f")));
            let r = std::fs::read(path).map_err(|e| e.to_string()).and_then(|b| crate::zip::unpack(&b, &tmp));
            match r {
                Ok(u) => {
                    skipped.extend(u.skipped);
                    let batch = crate::model::random_token(6);
                    for (f, inner) in u.files {
                        match self.import(&f, true) {
                            Ok(id) => {
                                if let Some(d) = self.lib.doc_mut(id) {
                                    d.batch = batch.clone();
                                }
                                ids.push(id)
                            }
                            Err(e) => skipped.push((inner, e)),
                        }
                    }
                    self.save();
                    if move_file {
                        let _ = std::fs::remove_file(path);
                    }
                }
                Err(e) => skipped.push((name, e)),
            }
            let _ = std::fs::remove_dir_all(&tmp);
            let _ = std::fs::remove_dir(self.storage().join("_upload"));
        } else if !crate::zip::is_doc_name(&name) && !crate::zip::is_zip_name(&name) {
            skipped.push((name, "Dateityp wird nicht unterstützt".into()));
        } else {
            match self.import(path, move_file) {
                Ok(id) => ids.push(id),
                Err(e) => skipped.push((name, e)),
            }
        }
        (ids, skipped)
    }

    /// Like `import`, but only documents `viewer` can see count as "already there".
    pub fn import_as(&mut self, path: &Path, move_file: bool, viewer: Option<&str>) -> Result<u64, String> {
        if let Some(r) = &mut self.remote {
            r.ops.push_back(crate::remote::Op::Upload(path.to_path_buf()));
            let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            self.log(format!("Wird zum Server hochgeladen: {name}"), false);
            return Ok(0);
        }
        self.reload_if_changed();
        let storage = self.storage();
        let r = self.lib.import_file(&storage, path, move_file, viewer, self.settings.default_private);
        match &r {
            Ok(id) => {
                let name = self.lib.doc(*id).map(|d| d.original_name.clone()).unwrap_or_default();
                self.log(format!("Aufgenommen: {name}"), false);
                self.save();
            }
            Err(e) => self.log(e.clone(), true),
        }
        r
    }

    pub fn process_now(&mut self, id: u64) {
        if let Some(d) = self.lib.doc_mut(id) {
            d.status = Status::Pending;
        }
        if let Some(r) = &mut self.remote {
            r.ops.push_back(crate::remote::Op::Process(id));
            if let Some(d) = r.snapshot.doc_mut(id) {
                d.status = Status::Pending;
            }
            self.poke();
            return;
        }
        if !self.queue.contains(&id) {
            self.queue.push_back(id);
        }
        self.save();
    }

    pub fn delete(&mut self, id: u64) {
        if let Some(r) = &mut self.remote {
            r.ops.push_back(crate::remote::Op::Delete(id));
            r.snapshot.documents.retain(|x| x.id != id);
            self.lib.documents.retain(|x| x.id != id);
            self.poke();
            return;
        }
        self.reload_if_changed();
        let storage = self.storage();
        if let Some(mut d) = self.lib.doc(id).cloned() {
            let name = Path::new(&d.file).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            let pref = for_owner(&d.owner, &format!("_papierkorb/{}_{}", d.id, name));
            let rel = available_path(&storage, pref, &d.file);
            if move_file(&storage, &d.file, &rel).is_ok() {
                remove_empty_dirs(&storage, &storage.join(&d.file));
                d.file = rel;
            }
            d.deleted = chrono::Local::now().format("%Y-%m-%d %H:%M").to_string();
            self.lib.documents.retain(|x| x.id != id);
            for o in self.lib.documents.iter_mut() {
                o.similar.retain(|s| *s != id);
            }
            let title = d.title.clone();
            self.lib.trash.push(d);
            self.log(format!("In den Papierkorb verschoben: {title}"), false);
            self.save();
        }
    }

    /// Takes a document back out of the trash.
    pub fn restore(&mut self, id: u64) -> Result<String, String> {
        self.reload_if_changed();
        let storage = self.storage();
        let pos = self.lib.trash.iter().position(|d| d.id == id).ok_or("Nicht im Papierkorb")?;
        let d = &self.lib.trash[pos];
        let pref = for_owner(&d.owner, &format!("_eingang/{id}_{}", crate::model::sanitize(&d.original_name)));
        let rel = available_path(&storage, pref, &d.file);
        move_file(&storage, &d.file, &rel).map_err(|e| e.to_string())?;
        if rel != d.file {
            remove_empty_dirs(&storage, &storage.join(&d.file));
        }
        let mut d = self.lib.trash.remove(pos);
        d.file = rel;
        d.deleted.clear();
        let title = d.title.clone();
        self.lib.documents.push(d);
        self.lib.documents.sort_by_key(|d| d.id);
        self.log(format!("Aus dem Papierkorb geholt: {title}"), false);
        self.save();
        self.refile(id);
        Ok(title)
    }

    /// Removes a document from the trash for good (file, older versions, preview).
    pub fn purge(&mut self, id: u64) {
        let storage = self.storage();
        let Some(pos) = self.lib.trash.iter().position(|d| d.id == id) else { return };
        let d = self.lib.trash.remove(pos);
        let _ = std::fs::remove_file(storage.join(&d.file));
        remove_empty_dirs(&storage, &storage.join(&d.file));
        for v in &d.versions {
            let _ = std::fs::remove_file(storage.join(&v.file));
            remove_empty_dirs(&storage, &storage.join(&v.file));
        }
        let _ = std::fs::remove_file(thumb_path(&storage, id));
        self.log(format!("Endgültig gelöscht: {}", d.title), false);
        self.save();
    }

    /// Empties trash entries older than 30 days.
    pub fn purge_old(&mut self) {
        let limit = chrono::Local::now().naive_local() - chrono::Duration::days(crate::model::TRASH_DAYS);
        let old: Vec<u64> = self
            .lib
            .trash
            .iter()
            .filter(|d| chrono::NaiveDateTime::parse_from_str(&d.deleted, "%Y-%m-%d %H:%M").map(|t| t < limit).unwrap_or(false))
            .map(|d| d.id)
            .collect();
        for id in old {
            self.purge(id);
        }
    }

    /// Makes document `new_id` the current version of `old_id`; the old file is kept as an earlier version.
    pub fn merge_version(&mut self, new_id: u64, old_id: u64) -> Result<(), String> {
        let storage = self.storage();
        let new = self.lib.doc(new_id).cloned().ok_or("Neues Dokument fehlt")?;
        let old = self.lib.doc(old_id).cloned().ok_or("Das ältere Dokument gibt es nicht mehr")?;
        let dir = for_owner(&old.owner, &format!(".versionen/{old_id}"));
        let fname = Path::new(&old.file).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let vrel = available_path(&storage, format!("{dir}/{}_{fname}", old.versions.len() + 1), "");
        let mut current = new.file.clone();
        if !new.owner.eq_ignore_ascii_case(&old.owner) {
            let pref = for_owner(&old.owner, &format!("_eingang/{new_id}_{}", crate::model::sanitize(&new.original_name)));
            current = available_path(&storage, pref, &new.file);
        }
        move_pair(&storage, &old.file, &vrel, &new.file, &current)?;
        remove_empty_dirs(&storage, &storage.join(&old.file));
        let now = chrono::Local::now().format("%Y-%m-%d %H:%M").to_string();
        {
            let d = self.lib.doc_mut(old_id).unwrap();
            d.versions.push(crate::model::Version {
                file: vrel,
                original_name: old.original_name.clone(),
                added: now,
                hash: old.hash.clone(),
                size: old.size,
                source: old.source.clone(),
            });
            d.file = current;
            d.hash = new.hash.clone();
            d.size = new.size;
            d.original_name = new.original_name.clone();
            d.content = new.content.clone();
            if !new.summary.is_empty() {
                d.summary = new.summary.clone();
            }
            for nd in &new.deadlines {
                if !d.deadlines.iter().any(|x| x.date == nd.date && x.kind == nd.kind) {
                    d.deadlines.push(nd.clone());
                }
            }
            d.status = Status::Done;
            d.similar.clear();
        }
        self.lib.documents.retain(|x| x.id != new_id);
        for o in self.lib.documents.iter_mut() {
            o.similar.retain(|s| *s != new_id);
        }
        let _ = std::fs::remove_file(thumb_path(&storage, new_id));
        let _ = std::fs::remove_file(thumb_path(&storage, old_id));
        self.log(format!("Neue Version von „{}“ gespeichert ({} ältere)", old.title, old.versions.len() + 1), false);
        self.save();
        self.refile(old_id);
        Ok(())
    }

    /// Brings an earlier version back as the current file (the current one becomes a version).
    pub fn restore_version(&mut self, id: u64, n: usize) -> Result<(), String> {
        let storage = self.storage();
        let d = self.lib.doc(id).cloned().ok_or("Nicht gefunden")?;
        let v = d.versions.get(n).cloned().ok_or("Diese Version gibt es nicht")?;
        let dir = for_owner(&d.owner, &format!(".versionen/{id}"));
        let fname = Path::new(&d.file).file_name().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
        let cur_rel = available_path(&storage, format!("{dir}/{}_{fname}", d.versions.len() + 1), "");
        let pref = for_owner(&d.owner, &format!("_eingang/{id}_{}", crate::model::sanitize(&v.original_name)));
        let back = available_path(&storage, pref, &d.file);
        move_pair(&storage, &d.file, &cur_rel, &v.file, &back)?;
        let now = chrono::Local::now().format("%Y-%m-%d %H:%M").to_string();
        {
            let doc = self.lib.doc_mut(id).unwrap();
            doc.versions.remove(n);
            doc.versions.push(crate::model::Version {
                file: cur_rel,
                original_name: d.original_name.clone(),
                added: now,
                hash: d.hash.clone(),
                size: d.size,
                source: d.source.clone(),
            });
            doc.file = back;
            doc.hash = v.hash;
            doc.size = v.size;
            doc.original_name = v.original_name;
            // read the text of the restored file again, but keep title, tags etc.
            doc.keep_meta = true;
            doc.status = Status::Pending;
        }
        let _ = std::fs::remove_file(thumb_path(&storage, id));
        self.log(format!("Ältere Version von „{}“ wiederhergestellt", d.title), false);
        self.queue.push_back(id);
        self.save();
        Ok(())
    }

    /// Undoes an automatic version: the current file becomes its own document again and
    /// the previous file is current again. Returns the id of the new document.
    pub fn split_version(&mut self, id: u64) -> Result<u64, String> {
        let storage = self.storage();
        let d = self.lib.doc(id).cloned().ok_or("Nicht gefunden")?;
        let v = d.versions.last().cloned().ok_or("Es gibt keine ältere Fassung")?;
        let new_id = self.lib.next_id.max(1);
        // current file -> own document
        let pref = for_owner(&d.owner, &format!("_eingang/{new_id}_{}", crate::model::sanitize(&d.original_name)));
        let new_rel = available_path(&storage, pref, "");
        // previous version -> current file again
        let pref = for_owner(&d.owner, &format!("_eingang/{id}_{}", crate::model::sanitize(&v.original_name)));
        let back = available_path(&storage, pref, &d.file);
        move_pair(&storage, &d.file, &new_rel, &v.file, &back)?;
        self.lib.next_id = new_id + 1;
        let stem = Path::new(&d.original_name).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        self.lib.documents.push(Document {
            id: new_id,
            title: stem.replace(['_', '-'], " "),
            original_name: d.original_name.clone(),
            file: new_rel,
            added: chrono::Local::now().format("%Y-%m-%d %H:%M").to_string(),
            created: chrono::Local::now().format("%Y-%m-%d").to_string(),
            status: Status::Pending,
            hash: d.hash.clone(),
            size: d.size,
            owner: d.owner.clone(),
            private: d.private,
            shared_with: d.shared_with.clone(),
            source: v.source.clone(),
            not_similar: vec![id],
            ..Default::default()
        });
        {
            let doc = self.lib.doc_mut(id).unwrap();
            doc.versions.pop();
            doc.file = back;
            doc.hash = v.hash;
            doc.size = v.size;
            doc.original_name = v.original_name;
            doc.auto_merged.clear();
            doc.keep_meta = true;
            doc.status = Status::Pending;
            if !doc.not_similar.contains(&new_id) {
                doc.not_similar.push(new_id);
            }
        }
        let _ = std::fs::remove_file(thumb_path(&storage, id));
        self.log(format!("„{}“ wieder in zwei Dokumente getrennt", d.title), false);
        self.queue.push_back(id);
        self.queue.push_back(new_id);
        self.save();
        Ok(new_id)
    }

    /// Re-applies the filing template to one document (after manual edits).
    pub fn refile(&mut self, id: u64) {
        // the server files documents itself after each change
        if !self.settings.filing_enabled || self.remote.is_some() {
            return;
        }
        let storage = self.storage();
        let tpl = self.settings.filing_template.clone();
        if let Some(d) = self.lib.doc(id) {
            if d.status != Status::Done {
                return;
            }
        }
        if let Err(e) = self.lib.file_document(&storage, id, &tpl) {
            self.log(format!("Einsortieren fehlgeschlagen: {e}"), true);
        }
        self.save();
    }

    pub fn counts(&self) -> (usize, usize, usize, usize) {
        let docs = &self.lib.documents;
        let pending = docs.iter().filter(|d| matches!(d.status, Status::Pending | Status::Processing)).count();
        let failed = docs.iter().filter(|d| matches!(d.status, Status::Failed(_))).count();
        let untagged = docs.iter().filter(|d| d.tags.is_empty()).count();
        (docs.len(), pending, failed, untagged)
    }
}

fn move_pair(storage: &Path, first: &str, first_dest: &str, second: &str, second_dest: &str) -> Result<(), String> {
    move_file(storage, first, first_dest).map_err(|e| e.to_string())?;
    if let Err(e) = move_file(storage, second, second_dest) {
        move_file(storage, first_dest, first).map_err(|rollback| format!("{e}; Rückgängig fehlgeschlagen: {rollback}"))?;
        return Err(e.to_string());
    }
    remove_empty_dirs(storage, &storage.join(first));
    if second != second_dest {
        remove_empty_dirs(storage, &storage.join(second));
    }
    Ok(())
}

fn mtime(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

pub fn thumb_path(storage: &Path, id: u64) -> PathBuf {
    storage.join(".vorschau").join(format!("{id}.png"))
}

/// Creates a small preview picture of the first page if there is none yet.
pub fn ensure_thumb(storage: &Path, doc: &Document) -> Option<PathBuf> {
    let out = thumb_path(storage, doc.id);
    if out.exists() {
        return Some(out);
    }
    let src = storage.join(&doc.file);
    std::fs::create_dir_all(out.parent()?).ok()?;
    if doc.is_pdf() {
        let prefix = out.with_extension("");
        let ok = std::process::Command::new("pdftoppm")
            .args(["-png", "-r", "45", "-f", "1", "-l", "1", "-singlefile"])
            .arg(&src)
            .arg(&prefix)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok && out.exists() {
            return Some(out);
        }
        None
    } else if doc.is_image() {
        let img = image::open(&src).ok()?;
        img.thumbnail(360, 500).save(&out).ok()?;
        Some(out)
    } else {
        None
    }
}

/// Starts the background worker. It runs as long as the program runs.
pub fn start_worker(shared: Shared) {
    std::thread::spawn(move || {
        let mut last_inbox = Instant::now() - Duration::from_secs(60);
        let mut last_purge = Instant::now() - Duration::from_secs(7200);
        loop {
            if last_purge.elapsed() > Duration::from_secs(3600) {
                last_purge = Instant::now();
                let mut core = shared.lock().unwrap();
                if !core.is_remote() {
                    core.reload_if_changed();
                    core.purge_old();
                }
            }
            std::thread::sleep(Duration::from_millis(700));
            // 1) housekeeping + pick a job
            let job = {
                let mut core = shared.lock().unwrap();
                if core.stopped {
                    return;
                }
                core.reload_if_changed();
                if last_inbox.elapsed() > Duration::from_secs(5) {
                    last_inbox = Instant::now();
                    poll_inbox(&mut core);
                }
                if core.paused || core.busy.is_some() {
                    None
                } else {
                    pick_job(&mut core)
                }
            };
            let Some((doc, settings, known)) = job else { continue };
            // 2) heavy work without holding the lock
            let storage = settings.storage();
            let path = storage.join(&doc.file);
            let progress = |stage: &str| {
                let mut core = shared.lock().unwrap();
                core.busy = Some((doc.id, stage.to_string()));
                core.poke();
            };
            let text = ai::extract_text(&settings, &path, &progress);
            // fresh uploads: drop unchanged ones, spot new versions (before spending AI time)
            if let (true, Ok((t, _))) = (doc.fresh, &text) {
                let mut core = shared.lock().unwrap();
                core.reload_if_changed();
                if !check_fresh(&mut core, doc.id, t) {
                    core.busy = None;
                    core.save();
                    continue;
                }
            }
            let class = match &text {
                Ok((t, _)) if settings.ai_enabled && !t.trim().is_empty() => {
                    progress("KI ordnet zu (Titel, Tags, Korrespondent)");
                    let k = ai::Known { tags: &known.0, correspondents: &known.1, doc_types: &known.2 };
                    Some(ai::classify(&settings, t, &k))
                }
                _ => None,
            };
            let _ = ensure_thumb(&storage, &doc);
            // 3) apply
            let mut core = shared.lock().unwrap();
            core.reload_if_changed();
            apply(&mut core, doc.id, text, class);
            core.busy = None;
            core.save();
        }
    });
}

/// First look at a just-uploaded document once its text is known.
/// Returns false when it was put aside because nothing changed.
fn check_fresh(core: &mut Core, id: u64, text: &str) -> bool {
    let Some(d) = core.lib.doc_mut(id) else { return false };
    d.fresh = false;
    d.content = text.to_string();
    let name = d.original_name.clone();
    if let Some(same) = core.lib.find_unchanged(id) {
        let other = core.lib.doc(same).map(|o| o.title.clone()).unwrap_or_default();
        if let Some(d) = core.lib.doc_mut(id) {
            d.status = Status::Done;
        }
        core.delete(id);
        core.log(format!("„{name}“ ist unverändert (gleicher Inhalt wie „{other}“) – verworfen, liegt 30 Tage im Papierkorb"), false);
        return false;
    }
    if core.lib.doc(id).map(|d| d.merge_into == 0).unwrap_or(false) {
        if let Some(target) = core.lib.find_version_target(id) {
            if let Some(d) = core.lib.doc_mut(id) {
                d.merge_into = target;
                d.auto_merged = "auto".into();
            }
        }
    }
    true
}

/// All files below a folder (sub folders included), hidden files left out.
fn walk_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut items: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    items.sort();
    for p in items {
        let hidden = p.file_name().map(|n| n.to_string_lossy().starts_with('.')).unwrap_or(true);
        if hidden {
            continue;
        }
        if p.is_dir() {
            walk_files(&p, out);
        } else if p.is_file() {
            out.push(p);
        }
    }
}

type KnownLists = (Vec<String>, Vec<String>, Vec<String>);

fn pick_job(core: &mut Core) -> Option<(Document, Settings, KnownLists)> {
    let mut id = None;
    while let Some(q) = core.queue.pop_front() {
        if core.lib.doc(q).is_some() {
            id = Some(q);
            break;
        }
    }
    if id.is_none() && core.settings.auto_process {
        id = core.lib.documents.iter().find(|d| d.status == Status::Pending).map(|d| d.id);
    }
    let id = id?;
    let doc = core.lib.doc_mut(id)?;
    doc.status = Status::Processing;
    let doc = doc.clone();
    let known = (
        core.lib.tags.iter().map(|t| t.name.clone()).collect(),
        core.lib.correspondents.clone(),
        core.lib.doc_types.clone(),
    );
    core.busy = Some((id, "Starte".into()));
    core.save();
    Some((doc, core.settings.clone(), known))
}

fn apply(
    core: &mut Core,
    id: u64,
    text: Result<(String, String), String>,
    class: Option<Result<ai::Classification, String>>,
) {
    let settings = core.settings.clone();
    let storage = core.storage();
    let Some(title) = core.lib.doc(id).map(|d| d.title.clone()) else { return };
    let (content, how) = match text {
        Ok(t) => t,
        Err(e) => {
            if let Some(d) = core.lib.doc_mut(id) {
                d.status = Status::Failed(format!("Texterkennung: {e}"));
            }
            core.log(format!("„{title}“: Texterkennung fehlgeschlagen – {e}"), true);
            return;
        }
    };
    let mut ai_error = None;
    let mut c = None;
    match class {
        Some(Ok(x)) => c = Some(x),
        Some(Err(e)) => ai_error = Some(e),
        None => {}
    }
    if let Some(c) = &c {
        for t in &c.tags {
            core.lib.ensure_tag(t);
        }
        core.lib.ensure_correspondent(&c.correspondent);
        core.lib.ensure_doc_type(&c.document_type);
    }
    let rules = core.lib.rules.clone();
    let mut new_tags = vec![];
    let keep_meta = core.lib.doc(id).map(|d| d.keep_meta).unwrap_or(false);
    {
        let Some(d) = core.lib.doc_mut(id) else { return };
        d.content = content;
        d.keep_meta = false;
        if let Some(c) = &c {
            // due dates: replace the ones found last time, keep manual and finished ones
            d.deadlines.retain(|x| !x.auto || x.done);
            for f in &c.deadlines {
                if !d.deadlines.iter().any(|x| x.date == f.date && x.kind.eq_ignore_ascii_case(&f.kind)) {
                    d.deadlines.push(crate::model::Deadline {
                        date: f.date.clone(),
                        kind: f.kind.clone(),
                        text: f.text.clone(),
                        auto: true,
                        ..Default::default()
                    });
                }
            }
            d.deadlines.sort_by(|a, b| a.date.cmp(&b.date));
        }
        if keep_meta {
            if let Some(c) = &c {
                if !c.summary.is_empty() {
                    d.summary = c.summary.clone();
                }
            }
        } else if let Some(c) = &c {
            if !c.title.trim().is_empty() {
                d.title = c.title.trim().to_string();
            }
            if !c.created.is_empty() {
                d.created = c.created.clone();
            }
            d.correspondent = c.correspondent.clone();
            d.doc_type = c.document_type.clone();
            d.summary = c.summary.clone();
            for t in &c.tags {
                if !d.tags.contains(t) {
                    d.tags.push(t.clone());
                }
            }
        }
        let haystack = format!("{} {} {}", d.title, d.original_name, d.content);
        for r in rules.iter().filter(|r| !keep_meta && r.matches(&haystack)) {
            for t in &r.add_tags {
                if !d.tags.contains(t) {
                    d.tags.push(t.clone());
                    new_tags.push(t.clone());
                }
            }
            if !r.correspondent.is_empty() {
                d.correspondent = r.correspondent.clone();
            }
            if !r.doc_type.is_empty() {
                d.doc_type = r.doc_type.clone();
            }
        }
        d.status = match &ai_error {
            Some(e) => Status::Failed(format!("KI: {e}")),
            None => Status::Done,
        };
    }
    for t in new_tags {
        core.lib.ensure_tag(&t);
    }
    let d = core.lib.doc(id).cloned().unwrap();
    core.lib.ensure_correspondent(&d.correspondent);
    core.lib.ensure_doc_type(&d.doc_type);
    // uploaded as a new version of another document: merge now that the text is known
    if d.merge_into != 0 {
        let target = d.merge_into;
        if let Err(e) = core.merge_version(id, target) {
            if let Some(x) = core.lib.doc_mut(id) {
                x.merge_into = 0;
                x.auto_merged.clear();
            }
            core.log(format!("„{}“ konnte nicht als neue Version gespeichert werden: {e}", d.title), true);
        } else {
            if !d.auto_merged.is_empty() {
                let mut title = String::new();
                if let Some(t) = core.lib.doc_mut(target) {
                    t.auto_merged = d.original_name.clone();
                    title = t.title.clone();
                }
                core.log(format!("„{}“ hat denselben Namen und geänderten Inhalt – automatisch als neue Version von „{title}“ gespeichert", d.original_name), false);
                core.save();
            }
            return;
        }
    }
    let similar = core.lib.find_similar(id);
    if !similar.is_empty() {
        if let Some(x) = core.lib.doc_mut(id) {
            x.similar = similar.clone();
        }
        let names: Vec<String> = similar.iter().filter_map(|s| core.lib.doc(*s)).map(|o| format!("„{}“", o.title)).collect();
        core.log(format!("„{}“ sieht fast genauso aus wie {} – mögliches Duplikat", d.title, names.join(", ")), false);
    }
    if let Some(e) = ai_error {
        core.log(format!("„{}“: Text erkannt ({how}), KI-Zuordnung fehlgeschlagen – {e}", d.title), true);
        return;
    }
    if settings.filing_enabled {
        if let Err(e) = core.lib.file_document(&storage, id, &settings.filing_template) {
            core.log(format!("Einsortieren fehlgeschlagen: {e}"), true);
        }
    }
    let file = core.lib.doc(id).map(|d| d.file.clone()).unwrap_or_default();
    core.log(format!("Fertig: „{}“ ({how}) → {file}", d.title), false);
}

fn poll_inbox(core: &mut Core) {
    let dir = core.settings.inbox_dir.trim().to_string();
    if dir.is_empty() {
        return;
    }
    let Ok(rd) = std::fs::read_dir(&dir) else { return };
    let mut files: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .filter(|p| {
            let n = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            !n.starts_with('.') && !n.ends_with(".part") && !n.ends_with(".tmp")
        })
        .filter(|p| {
            // only files that stopped changing (scanner finished writing)
            mtime(p).and_then(|m| m.elapsed().ok()).map(|e| e > Duration::from_secs(3)).unwrap_or(false)
        })
        .collect();
    files.sort();
    for f in files {
        // ZIPs dropped into the scanner folder are unpacked, too
        let name = f.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        if crate::zip::is_zip_name(&name) {
            let (ids, skipped) = core.import_many(&f, true);
            core.log(format!("ZIP „{name}“ aus dem Eingangsordner: {} aufgenommen, {} übersprungen", ids.len(), skipped.len()), false);
        } else {
            let _ = core.import(&f, true);
        }
    }
}

/// Demo content used when the window is started with --screenshot and the library is empty.
pub fn demo_library() -> Library {
    let mut lib = Library::starter();
    let docs = [
        ("Stromrechnung November", "Stadtwerke Nord", "Rechnung", &["Rechnung", "Wohnung"][..], "2026-11-28",
         "Abschlag 84,00 €, fällig am 15.12.2026. Vertragsnummer 4471-22."),
        ("Kfz-Versicherung Beitragsanpassung", "Allsicher Versicherung", "Brief", &["Versicherung", "Auto"][..], "2026-11-20",
         "Neuer Jahresbeitrag 512,40 € ab 01.01.2027, Sonderkündigungsrecht bis 31.12."),
        ("Einkommensteuerbescheid 2025", "Finanzamt Mitte", "Bescheid", &["Steuer", "Wichtig"][..], "2026-10-02",
         "Erstattung 734,12 €. Einspruchsfrist ein Monat ab Bekanntgabe."),
        ("Mietvertrag Wohnung Lindenstraße", "Hausverwaltung Berger", "Vertrag", &["Vertrag", "Wohnung"][..], "2024-03-01",
         "Kaltmiete 890 €, Kaution drei Monatsmieten, Kündigungsfrist drei Monate."),
        ("Laborbefund Blutbild", "Praxis Dr. Sommer", "Brief", &["Gesundheit"][..], "2026-09-14",
         "Alle Werte im Normbereich, Kontrolle in zwölf Monaten empfohlen."),
        ("Handyvertrag Rechnung Oktober", "Funknetz AG", "Rechnung", &["Rechnung"][..], "2026-10-31",
         "Rechnungsbetrag 19,99 €, Abbuchung am 05.11."),
        ("Kontoauszug 10/2026", "Sparkasse am See", "Kontoauszug", &["Bank"][..], "2026-10-31",
         "Kontostand zum Monatsende 2.418,55 €."),
        ("Garantieschein Waschmaschine", "Elektro Kaiser", "Quittung", &["Garantie"][..], "2025-06-12",
         "Kaufpreis 649 €, Garantie bis 06/2028."),
    ];
    for (i, (title, corr, typ, tags, date, summary)) in docs.iter().enumerate() {
        for t in tags.iter() {
            lib.ensure_tag(t);
        }
        lib.ensure_correspondent(corr);
        lib.documents.push(Document {
            id: i as u64 + 1,
            title: title.to_string(),
            original_name: format!("scan_{:04}.pdf", 120 + i),
            file: format!("{corr}/{}/{date} {title}.pdf", &date[0..4]),
            added: format!("{date} 09:1{}", i % 10),
            created: date.to_string(),
            correspondent: corr.to_string(),
            doc_type: typ.to_string(),
            tags: tags.iter().map(|s| s.to_string()).collect(),
            content: format!("{title}\n{corr}\n{summary}"),
            summary: summary.to_string(),
            status: Status::Done,
            size: 120_000 + i as u64 * 7300,
            ..Default::default()
        });
    }
    lib.documents.push(Document {
        id: 9,
        title: "scan 0131".into(),
        original_name: "scan_0131.pdf".into(),
        file: "_eingang/9_scan_0131.pdf".into(),
        added: "2026-12-10 08:02".into(),
        created: "2026-12-10".into(),
        status: Status::Processing,
        ..Default::default()
    });
    lib.next_id = 10;
    lib
}
