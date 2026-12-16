//! Minimal IMAP client (TLS, port 993): fetches unread mails and imports their
//! PDF / image attachments. Mails are marked as read afterwards.

use crate::engine::Shared;
use crate::model::Settings;
use mail_parser::{MessageParser, MimeHeaders};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

type Tls = rustls::StreamOwned<rustls::ClientConnection, TcpStream>;

struct Imap {
    r: BufReader<Tls>,
    n: u32,
}

impl Imap {
    #[allow(deprecated)]
    fn connect(host: &str, port: u16) -> Result<Imap, String> {
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let config = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .map_err(|e| e.to_string())?
            .with_root_certificates(roots)
            .with_no_client_auth();
        let name = rustls::pki_types::ServerName::try_from(host.to_string()).map_err(|e| e.to_string())?;
        let conn = rustls::ClientConnection::new(Arc::new(config), name).map_err(|e| e.to_string())?;
        let mut tcp = TcpStream::connect((host, port)).map_err(|e| format!("Mailserver nicht erreichbar: {e}"))?;
        tcp.set_read_timeout(Some(Duration::from_secs(60))).ok();
        let starttls = port == 143;
        if starttls {
            // plain greeting, then upgrade the connection
            raw_line(&mut tcp)?;
            tcp.write_all(b"s0 STARTTLS\r\n").map_err(|e| e.to_string())?;
            loop {
                let l = raw_line(&mut tcp)?;
                if let Some(rest) = l.strip_prefix("s0 ") {
                    if !rest.starts_with("OK") {
                        return Err(format!("Mailserver lehnt Verschlüsselung ab: {rest}"));
                    }
                    break;
                }
            }
        }
        let mut imap = Imap { r: BufReader::new(rustls::StreamOwned::new(conn, tcp)), n: 0 };
        if !starttls {
            imap.line()?; // greeting
        }
        Ok(imap)
    }

    fn line(&mut self) -> Result<Vec<u8>, String> {
        let mut buf = vec![];
        self.r.read_until(b'\n', &mut buf).map_err(|e| e.to_string())?;
        if buf.is_empty() {
            return Err("Verbindung vom Mailserver getrennt".into());
        }
        Ok(buf)
    }

    /// Sends a command, returns untagged lines and literals.
    fn cmd(&mut self, c: &str) -> Result<(Vec<String>, Vec<Vec<u8>>), String> {
        self.n += 1;
        let tag = format!("a{}", self.n);
        let s = self.r.get_mut();
        s.write_all(format!("{tag} {c}\r\n").as_bytes()).map_err(|e| e.to_string())?;
        s.flush().map_err(|e| e.to_string())?;
        let mut lines = vec![];
        let mut literals = vec![];
        loop {
            let raw = self.line()?;
            let l = String::from_utf8_lossy(&raw).trim_end().to_string();
            // literal {123}
            if l.ends_with('}') {
                if let Some(start) = l.rfind('{') {
                    if let Ok(len) = l[start + 1..l.len() - 1].parse::<usize>() {
                        let mut data = vec![0u8; len];
                        self.r.read_exact(&mut data).map_err(|e| e.to_string())?;
                        literals.push(data);
                        lines.push(l);
                        continue;
                    }
                }
            }
            if let Some(rest) = l.strip_prefix(&format!("{tag} ")) {
                if rest.starts_with("OK") {
                    return Ok((lines, literals));
                }
                return Err(format!("Mailserver: {rest}"));
            }
            lines.push(l);
        }
    }
}

/// Reads one line from the unencrypted connection (byte by byte, so nothing of the TLS handshake is swallowed).
fn raw_line(tcp: &mut TcpStream) -> Result<String, String> {
    let mut buf = vec![];
    let mut b = [0u8; 1];
    loop {
        let n = tcp.read(&mut b).map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("Verbindung vom Mailserver getrennt".into());
        }
        buf.push(b[0]);
        if b[0] == b'\n' || buf.len() > 8192 {
            break;
        }
    }
    Ok(String::from_utf8_lossy(&buf).trim_end().to_string())
}

fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Fetches unread mails. Returns (mails looked at, attachments imported).
pub fn fetch(shared: &Shared) -> Result<(usize, usize), String> {
    let s: Settings = shared.lock().unwrap().settings.clone();
    if s.mail_host.trim().is_empty() || s.mail_user.trim().is_empty() {
        return Err("E-Mail-Zugang ist nicht eingerichtet".into());
    }
    let mut imap = Imap::connect(s.mail_host.trim(), s.mail_port)?;
    imap.cmd(&format!("LOGIN {} {}", quote(s.mail_user.trim()), quote(&s.mail_pass)))
        .map_err(|e| format!("Anmeldung fehlgeschlagen ({e})"))?;
    let folder = if s.mail_folder.trim().is_empty() { "INBOX" } else { s.mail_folder.trim() };
    imap.cmd(&format!("SELECT {}", quote(folder)))?;
    let (lines, _) = imap.cmd("UID SEARCH UNSEEN")?;
    let uids: Vec<u64> = lines
        .iter()
        .filter_map(|l| l.strip_prefix("* SEARCH"))
        .flat_map(|r| r.split_whitespace().filter_map(|x| x.parse().ok()).collect::<Vec<u64>>())
        .collect();
    let tmp = std::env::temp_dir().join(format!("ablage-mail-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    let mut imported = 0;
    for uid in &uids {
        let (_, lits) = imap.cmd(&format!("UID FETCH {uid} BODY.PEEK[]"))?;
        let Some(raw) = lits.into_iter().max_by_key(|l| l.len()) else { continue };
        let Some(msg) = MessageParser::default().parse(&raw) else { continue };
        let subject = msg.subject().unwrap_or("(ohne Betreff)").to_string();
        let from = msg
            .from()
            .and_then(|a| a.first())
            .map(|a| a.name().or(a.address()).unwrap_or("").to_string())
            .unwrap_or_default();
        for (i, part) in msg.attachments().enumerate() {
            let name = part.attachment_name().unwrap_or("anhang").to_string();
            let lower = name.to_lowercase();
            let ct = part
                .content_type()
                .map(|c| format!("{}/{}", c.ctype(), c.subtype().unwrap_or("")))
                .unwrap_or_default()
                .to_lowercase();
            let ok_ext = [".pdf", ".png", ".jpg", ".jpeg", ".tif", ".tiff", ".webp"].iter().any(|e| lower.ends_with(e));
            if !(ok_ext || ct == "application/pdf") {
                continue;
            }
            let mut fname = crate::model::sanitize(&name);
            if !fname.to_lowercase().contains('.') {
                fname.push_str(".pdf");
            }
            let path = tmp.join(format!("{uid}_{i}_{fname}"));
            if std::fs::write(&path, part.contents()).is_err() {
                continue;
            }
            let mut core = shared.lock().unwrap();
            if let Ok(id) = core.import(&path, true) {
                let owner = core.settings.mail_owner.clone();
                let private = core.settings.default_private && !owner.is_empty();
                if let Some(d) = core.lib.doc_mut(id) {
                    d.source = format!("E-Mail von {from}: {subject}");
                    d.owner = owner;
                    d.private = private;
                }
                core.save();
                imported += 1;
            }
        }
        let _ = imap.cmd(&format!("UID STORE {uid} +FLAGS (\\Seen)"));
    }
    let _ = imap.cmd("LOGOUT");
    let _ = std::fs::remove_dir_all(&tmp);
    Ok((uids.len(), imported))
}

/// Polls the mailbox every few minutes while enabled.
pub fn start_poller(shared: Shared) {
    std::thread::spawn(move || {
        let mut waited = u64::MAX / 2;
        loop {
            std::thread::sleep(Duration::from_secs(30));
            waited += 30;
            let (enabled, interval) = {
                let c = shared.lock().unwrap();
                if c.stopped {
                    return;
                }
                (c.settings.mail_enabled, c.settings.mail_interval_min.max(1) * 60)
            };
            if !enabled || waited < interval {
                continue;
            }
            waited = 0;
            run_and_log(&shared);
        }
    });
}

pub fn run_and_log(shared: &Shared) {
    let r = fetch(shared);
    let mut c = shared.lock().unwrap();
    match r {
        Ok((0, _)) => c.log("E-Mail: keine neuen Nachrichten", false),
        Ok((m, a)) => c.log(format!("E-Mail: {m} neue Nachrichten, {a} Anhänge übernommen"), false),
        Err(e) => c.log(format!("E-Mail-Abruf: {e}"), true),
    }
}
