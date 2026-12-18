//! Minimal IMAP client (TLS, port 993): fetches unread mails and imports their
//! PDF / image attachments. Mails are marked as read afterwards.

use crate::engine::{Core, Shared};
use crate::model::Settings;
use mail_parser::{Message, MessageParser, MimeHeaders};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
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

fn attachment_owner<'a>(settings: &'a Settings, msg: &Message<'_>) -> Option<&'a str> {
    let fallback = settings.mail_owner.trim();
    let fallback = (!fallback.is_empty()).then_some(fallback);
    let Some(from) = msg.from() else { return fallback };
    let mut senders = from.iter();
    let sender = senders.next().and_then(|addr| addr.address()).map(str::trim);
    let Some(sender) = sender.filter(|s| !s.is_empty()) else { return fallback };
    if senders.next().is_some() {
        return fallback;
    }

    let mut accounts = settings.users.iter().filter(|u| u.email.trim().eq_ignore_ascii_case(sender));
    match (accounts.next(), accounts.next()) {
        (Some(account), None) => Some(account.name.as_str()),
        _ => fallback,
    }
}

fn import_attachments(core: &mut Core, msg: &Message<'_>, tmp: &Path, uid: u64) -> usize {
    let owner = attachment_owner(&core.settings, msg).map(str::to_owned);
    let subject = msg.subject().unwrap_or("(ohne Betreff)");
    let from = msg.from().and_then(|a| a.first()).and_then(|a| a.name().or(a.address())).unwrap_or("");
    let mut imported = 0;
    for (i, part) in msg.attachments().enumerate() {
        let name = part.attachment_name().unwrap_or("anhang");
        let lower = name.to_lowercase();
        let ct = part.content_type().map(|c| format!("{}/{}", c.ctype(), c.subtype().unwrap_or(""))).unwrap_or_default();
        let ok_ext = [".pdf", ".png", ".jpg", ".jpeg", ".tif", ".tiff", ".webp"].iter().any(|e| lower.ends_with(e));
        if !(ok_ext || ct.eq_ignore_ascii_case("application/pdf")) {
            continue;
        }
        let mut fname = crate::model::sanitize(name);
        if !fname.contains('.') {
            fname.push_str(".pdf");
        }
        let path = tmp.join(format!("{uid}_{i}_{fname}"));
        if std::fs::write(&path, part.contents()).is_err() {
            continue;
        }
        if let Ok(id) = core.import_as(&path, true, owner.as_deref()) {
            if let Some(d) = core.lib.doc_mut(id) {
                d.source = format!("E-Mail von {from}: {subject}");
            }
            core.save();
            imported += 1;
        }
    }
    imported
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
    let tmp = std::env::temp_dir().join(format!("ablage-mail-{}", crate::model::random_token(12)));
    std::fs::create_dir(&tmp).map_err(|e| e.to_string())?;
    let mut imported = 0;
    for uid in &uids {
        let lits = match imap.cmd(&format!("UID FETCH {uid} BODY.PEEK[]")) {
            Ok((_, lits)) => lits,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&tmp);
                return Err(e);
            }
        };
        let Some(raw) = lits.into_iter().max_by_key(|l| l.len()) else { continue };
        let Some(msg) = MessageParser::default().parse(&raw) else { continue };
        imported += import_attachments(&mut shared.lock().unwrap(), &msg, &tmp, *uid);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{random_token, User};
    use std::fs;

    fn account(name: &str, email: &str) -> User {
        User { name: name.into(), email: email.into(), ..Default::default() }
    }

    #[test]
    fn ambiguous_and_unknown_senders_use_the_configured_fallback() {
        let mut settings = Settings {
            mail_owner: "Eingang".into(),
            users: vec![account("Anna", "anna@example.org"), account("Bob", "bob@example.org")],
            ..Default::default()
        };
        let parser = MessageParser::default();
        let unknown = parser.parse(b"From: unknown@example.org\r\nTo: anna@example.org\r\nReply-To: bob@example.org\r\n\r\n").unwrap();
        assert_eq!(attachment_owner(&settings, &unknown), Some("Eingang"));
        let multiple = parser.parse(b"From: anna@example.org, bob@example.org\r\n\r\n").unwrap();
        assert_eq!(attachment_owner(&settings, &multiple), Some("Eingang"));
        let sender = parser.parse(b"From: ANNA@example.org\r\n\r\n").unwrap();
        assert_eq!(attachment_owner(&settings, &sender), Some("Anna"));
        settings.users[1].email = "anna@example.org".into();
        settings.mail_owner.clear();
        assert_eq!(attachment_owner(&settings, &sender), None);
    }

    #[test]
    fn attachment_is_imported_into_the_matching_accounts_folder() {
        let raw = b"From: Bob <ANNA@example.org>\r\nTo: archiv@example.org\r\nSubject: Rechnung\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=test\r\n\r\n--test\r\nContent-Type: application/pdf\r\nContent-Disposition: attachment; filename=rechnung.pdf\r\nContent-Transfer-Encoding: base64\r\n\r\nJVBERi0xLjQ=\r\n--test--\r\n";
        let msg = MessageParser::default().parse(raw).unwrap();
        let root = std::env::temp_dir().join(format!("ablage-mail-test-{}", random_token(12)));
        let staging = root.join("staging");
        fs::create_dir_all(&staging).unwrap();
        let mut core = Core::new(Settings {
            storage_dir: root.to_string_lossy().into(),
            mail_owner: "Bob".into(),
            default_private: true,
            users: vec![account("Anna", "anna@example.org"), account("Bob", "bob@example.org")],
            ..Default::default()
        });
        assert_eq!(import_attachments(&mut core, &msg, &staging, 1), 1);
        let doc = &core.lib.documents[0];
        assert_eq!(doc.owner, "Anna");
        assert!(doc.visible_to(Some("Anna")));
        assert!(!doc.visible_to(Some("Bob")));
        assert!(doc.file.starts_with("_benutzer/konto-anna/"));
        assert_eq!(fs::read(root.join(&doc.file)).unwrap(), b"%PDF-1.4");
        fs::remove_dir_all(root).unwrap();
    }
}
