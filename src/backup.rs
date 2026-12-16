//! Nightly backup of the whole archive with rsync: to a Synology/NAS (rsync service, user + password)
//! or to a folder on the server (e.g. a mounted share or USB disk).
//!
//! Layout on the target:
//!   <Ziel>/                 exact copy of the archive (documents, bibliothek.json, settings)
//!   <Ziel>/_alt/<Zeitpunkt>/ files that were changed or deleted since the previous backup
//! so a deleted or overwritten document can always be fetched back.

use crate::engine::Shared;
use crate::model::Settings;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Status {
    pub running: bool,
    /// Day of the last attempt (YYYY-MM-DD), used by the nightly schedule.
    pub last_day: String,
    pub last_time: String,
    pub last_ok: bool,
    pub last_message: String,
    pub last_success: String,
}

static STATE: Mutex<Option<Status>> = Mutex::new(None);

fn status_file(storage: &Path) -> PathBuf {
    storage.join(".sicherung.json")
}

pub fn status(storage: &Path) -> Status {
    let mut g = STATE.lock().unwrap();
    if g.is_none() {
        let s = std::fs::read_to_string(status_file(storage))
            .ok()
            .and_then(|t| serde_json::from_str::<Status>(&t).ok())
            .unwrap_or_default();
        *g = Some(Status { running: false, ..s });
    }
    g.clone().unwrap()
}

fn set_status(storage: &Path, st: &Status) {
    *STATE.lock().unwrap() = Some(st.clone());
    let _ = std::fs::write(status_file(storage), serde_json::to_string_pretty(st).unwrap());
}

/// Where the backup goes, as rsync destination, plus the password for the rsync service.
struct Target {
    dest: String,
    password: Option<String>,
    shown: String,
}

fn clean(s: &str) -> String {
    s.trim().trim_matches('/').to_string()
}

fn target(s: &Settings, storage: &Path) -> Result<Target, String> {
    if s.backup_mode == "ordner" {
        let dir = s.backup_dir.trim();
        if dir.is_empty() {
            return Err("Bitte einen Zielordner angeben.".into());
        }
        let dir = PathBuf::from(dir);
        if !dir.is_dir() {
            return Err(format!("Den Ordner {} gibt es nicht (ist die Freigabe eingehängt?).", dir.display()));
        }
        let real = dir.canonicalize().unwrap_or(dir.clone());
        let store = storage.canonicalize().unwrap_or(storage.to_path_buf());
        if real.starts_with(&store) {
            return Err("Der Zielordner liegt im Ablage-Ordner selbst – bitte einen anderen wählen.".into());
        }
        // always a dedicated subfolder: nothing else in the chosen folder is ever touched
        let dest = real.join("Ablage-Sicherung");
        Ok(Target { shown: dest.display().to_string(), dest: format!("{}/", dest.display()), password: None })
    } else {
        let host = s.backup_host.trim().trim_start_matches("smb://").trim_start_matches("\\\\").trim_end_matches('/');
        let share = clean(&s.backup_share);
        let sub = clean(&s.backup_path);
        let user = s.backup_user.trim();
        if host.is_empty() || share.is_empty() || user.is_empty() {
            return Err("Bitte Adresse des NAS, Freigabe und Benutzer angeben.".into());
        }
        if sub.is_empty() {
            return Err("Bitte einen Unterordner angeben (z. B. Ablage-Sicherung), damit nichts anderes in der Freigabe angefasst wird.".into());
        }
        if share.contains('/') {
            return Err("Bei „Freigabe“ nur den Namen des freigegebenen Ordners eintragen, Unterordner gehören ins Feld darunter.".into());
        }
        Ok(Target {
            dest: format!("rsync://{user}@{host}/{share}/{sub}/"),
            password: Some(s.backup_pass.clone()),
            shown: format!("{host} › {share} › {sub}"),
        })
    }
}

fn rsync(t: &Target, args: &[String]) -> Result<String, String> {
    let mut cmd = Command::new("rsync");
    cmd.env("LC_ALL", "C").args(args);
    if let Some(p) = &t.password {
        cmd.env("RSYNC_PASSWORD", p);
    }
    let out = cmd.output().map_err(|_| {
        "Das Programm rsync fehlt auf dem Server. Installieren mit: sudo apt install rsync".to_string()
    })?;
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let code = out.status.code().unwrap_or(-1);
    // 24 = some files vanished while copying (e.g. a temp file) – the backup is still fine
    if code == 0 || code == 24 {
        Ok(stdout)
    } else {
        Err(explain(code, &stderr, t))
    }
}

/// Turns rsync's error output into advice a non-technical person can act on.
fn explain(code: i32, err: &str, t: &Target) -> String {
    let e = err.to_lowercase();
    let first = err.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").to_string();
    if e.contains("account system disabled") {
        "Auf dem Synology sind rsync-Konten noch ausgeschaltet. In DSM: Systemsteuerung › Dateidienste › rsync › \
         Haken bei „rsync-Konto aktivieren“ › „rsync-Konto bearbeiten“ › Konto mit Name und Passwort anlegen › Übernehmen. \
         Dieses rsync-Konto dann hier als Benutzer und Passwort eintragen."
            .into()
    } else if e.contains("auth failed") {
        "Anmeldung am NAS abgelehnt: Benutzer oder Passwort falsch – oder der Benutzer darf rsync nicht nutzen \
         (DSM: Systemsteuerung › Benutzer › Benutzer bearbeiten › Anwendungen › rsync erlauben)."
            .into()
    } else if e.contains("unknown module") {
        "Diese Freigabe gibt es auf dem NAS nicht. Bitte den Namen genau wie in DSM eintragen (Groß-/Kleinschreibung beachten).".into()
    } else if e.contains("connection refused") || (code == 10 && t.password.is_some()) {
        "Das NAS nimmt keine rsync-Verbindung an. In DSM einschalten: Systemsteuerung › Dateidienste › rsync › „rsync-Dienst aktivieren“.".into()
    } else if e.contains("no route") || e.contains("timed out") || e.contains("timeout") || e.contains("name or service not known") || e.contains("could not resolve") {
        "Das NAS ist nicht erreichbar. Adresse prüfen (z. B. 192.168.1.20 oder diskstation.local) und ob es eingeschaltet ist.".into()
    } else if e.contains("permission denied") {
        format!("Keine Schreibrechte im Ziel. Der Benutzer braucht Lese-/Schreibrecht auf die Freigabe. ({first})")
    } else if e.contains("no space") {
        "Auf dem Ziel ist kein Platz mehr frei.".into()
    } else {
        format!("Sicherung fehlgeschlagen (rsync {code}): {first}")
    }
}

fn stat_line(out: &str, key: &str) -> Option<u64> {
    out.lines()
        .find(|l| l.trim_start().starts_with(key))
        .and_then(|l| l.split(':').nth(1))
        .map(|v| v.trim().split_whitespace().next().unwrap_or("").replace(',', ""))
        .and_then(|v| v.parse().ok())
}

fn human(bytes: u64) -> String {
    let mb = bytes as f64 / 1_048_576.0;
    if mb >= 1024.0 {
        format!("{:.1} GB", mb / 1024.0)
    } else if mb < 1.0 {
        "unter 1 MB".into()
    } else {
        format!("{mb:.0} MB")
    }
}

/// Checks that the target answers (NAS: login and shared folder; folder: writable).
pub fn test(s: &Settings) -> Result<String, String> {
    let storage = s.storage();
    let t = target(s, &storage)?;
    if s.backup_mode == "ordner" {
        let dir = PathBuf::from(s.backup_dir.trim());
        let probe = dir.join(".ablage-schreibtest");
        std::fs::write(&probe, b"ok").map_err(|e| format!("Kann im Ordner nicht schreiben: {e}"))?;
        let _ = std::fs::remove_file(&probe);
        return Ok(format!("Ordner ist beschreibbar. Die Sicherung landet in {}", t.shown));
    }
    let share = clean(&s.backup_share);
    let root = format!("rsync://{}@{}/{}/", s.backup_user.trim(), s.backup_host.trim().trim_end_matches('/'), share);
    let probe = Target { dest: root.clone(), password: t.password.clone(), shown: String::new() };
    rsync(&probe, &["--list-only".into(), "--contimeout=10".into(), "--timeout=20".into(), root])?;
    Ok(format!("Verbindung klappt – Freigabe „{share}“ gefunden. Die Sicherung landet in {}", t.shown))
}

/// Runs one backup now (blocking). Returns the message shown to the person.
pub fn run(shared: &Shared) -> Result<String, String> {
    let (settings, storage) = {
        let c = shared.lock().unwrap();
        (c.settings.clone(), c.storage())
    };
    let mut st = status(&storage);
    if st.running {
        return Err("Eine Sicherung läuft gerade schon.".into());
    }
    let now = chrono::Local::now();
    st.running = true;
    st.last_day = now.format("%Y-%m-%d").to_string();
    set_status(&storage, &st);
    let started = Instant::now();

    let result: Result<String, String> = (|| {
        let t = target(&settings, &storage)?;
        let stamp = now.format("%Y-%m-%d_%H%M").to_string();
        let mut args: Vec<String> = [
            "-rlt", "--delete", "--backup", "--stats",
            "--exclude=/_alt/", "--exclude=/.vorschau/", "--exclude=/.sitzungen.json", "--exclude=/.sicherung.json", "--exclude=*.tmp",
            "--timeout=300",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        args.push(format!("--backup-dir=_alt/{stamp}"));
        if t.password.is_some() {
            args.push("--contimeout=20".into());
        } else {
            std::fs::create_dir_all(t.dest.trim_end_matches('/')).map_err(|e| format!("Zielordner nicht anlegbar: {e}"))?;
        }
        args.push(format!("{}/", storage.display()));
        let cfg = Settings::config_path();
        if cfg.is_file() {
            args.push(cfg.display().to_string());
        }
        args.push(t.dest.clone());
        let out = rsync(&t, &args)?;
        let files = stat_line(&out, "Number of regular files transferred").unwrap_or(0);
        let total = stat_line(&out, "Total file size").unwrap_or(0);
        Ok(format!("{files} Datei(en) übertragen, gesichert sind {} · Ziel: {}", human(total), t.shown))
    })();

    let secs = started.elapsed().as_secs();
    st.running = false;
    st.last_time = chrono::Local::now().format("%d.%m.%Y %H:%M").to_string();
    match &result {
        Ok(m) => {
            st.last_ok = true;
            st.last_message = format!("{m} · Dauer {secs} s");
            st.last_success = st.last_time.clone();
        }
        Err(e) => {
            st.last_ok = false;
            st.last_message = e.clone();
        }
    }
    set_status(&storage, &st);
    let mut c = shared.lock().unwrap();
    match &result {
        Ok(m) => c.log(format!("Sicherung fertig: {m}"), false),
        Err(e) => c.log(format!("Sicherung fehlgeschlagen: {e}"), true),
    }
    result
}

/// Starts a backup in the background.
pub fn run_in_background(shared: Shared) {
    std::thread::spawn(move || {
        let _ = run(&shared);
    });
}

/// Nightly schedule: once per day at the chosen hour; catches up later that day if the server was off.
pub fn start_scheduler(shared: Shared) {
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(60));
        let (enabled, hour, storage, stopped) = {
            let c = shared.lock().unwrap();
            (c.settings.backup_enabled, c.settings.backup_hour.min(23), c.storage(), c.stopped)
        };
        if stopped {
            break;
        }
        if !enabled {
            continue;
        }
        let now = chrono::Local::now();
        let today = now.format("%Y-%m-%d").to_string();
        let st = status(&storage);
        use chrono::Timelike;
        if !st.running && st.last_day != today && now.hour() >= hour {
            let _ = run(&shared);
        }
    });
}
