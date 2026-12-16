//! Reminders for due dates: once a day every family member with a push address gets one message
//! listing what is due soon (ntfy-compatible: plain HTTP POST with a few headers).

use crate::engine::Shared;
use std::time::Duration;

/// Sends one push message. `click` opens the Ablage when tapped.
pub fn send(url: &str, title: &str, body: &str, click: &str) -> Result<(), String> {
    let url = url.trim();
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err("Die Adresse muss mit https:// beginnen, z. B. https://ntfy.sh/mein-geheimes-thema".into());
    }
    let agent = ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(10)).timeout(Duration::from_secs(20)).build();
    let mut req = agent.post(url).set("Title", &ascii_header(title)).set("Tags", "date");
    if !click.is_empty() {
        req = req.set("Click", click);
    }
    match req.send_string(body) {
        Ok(_) => Ok(()),
        Err(ureq::Error::Status(code, _)) => Err(format!("Der Benachrichtigungsdienst antwortet mit HTTP {code}.")),
        Err(e) => Err(format!("Benachrichtigung nicht zustellbar: {e}")),
    }
}

/// HTTP headers must be ASCII; ntfy decodes RFC 2047 encoded words for non-ASCII titles.
fn ascii_header(s: &str) -> String {
    if s.is_ascii() {
        s.to_string()
    } else {
        use base64::Engine as _;
        format!("=?UTF-8?B?{}?=", base64::engine::general_purpose::STANDARD.encode(s.as_bytes()))
    }
}

fn fmt_date(d: &str) -> String {
    chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").map(|x| x.format("%d.%m.").to_string()).unwrap_or_else(|_| d.to_string())
}

/// One round: collects due dates per person, sends one message each and remembers who got what.
pub fn run_once(shared: &Shared) {
    let today = chrono::Local::now().date_naive();
    let (users, base) = {
        let c = shared.lock().unwrap();
        (c.settings.users.clone(), c.settings.public_url.trim().trim_end_matches('/').to_string())
    };
    for u in users.iter().filter(|u| !u.notify_url.trim().is_empty()) {
        let days = if u.remind_days == 0 { 7 } else { u.remind_days } as i64;
        let mut lines = vec![];
        let mut marks = vec![];
        let mut first_doc = 0;
        {
            let c = shared.lock().unwrap();
            for d in c.lib.documents.iter().filter(|d| d.visible_to(Some(&u.name))) {
                for (i, f) in d.deadlines.iter().enumerate() {
                    if f.done || f.reminded.iter().any(|r| r.eq_ignore_ascii_case(&u.name)) {
                        continue;
                    }
                    let Ok(date) = chrono::NaiveDate::parse_from_str(&f.date, "%Y-%m-%d") else { continue };
                    let left = (date - today).num_days();
                    // remind within the window; overdue ones only up to two weeks back
                    if left > days || left < -14 {
                        continue;
                    }
                    let when = match left {
                        l if l < 0 => format!("überfällig seit {}", fmt_date(&f.date)),
                        0 => "heute".into(),
                        1 => "morgen".into(),
                        l => format!("in {l} Tagen ({})", fmt_date(&f.date)),
                    };
                    let what = if f.text.is_empty() { d.title.clone() } else { format!("{} – {}", d.title, f.text) };
                    lines.push((f.date.clone(), format!("• {}: {what} ({when})", f.kind)));
                    marks.push((d.id, i));
                    if first_doc == 0 {
                        first_doc = d.id;
                    }
                }
            }
        }
        if lines.is_empty() {
            continue;
        }
        lines.sort();
        let title = if lines.len() == 1 { "Papyrix: eine Frist steht an".to_string() } else { format!("Papyrix: {} Fristen stehen an", lines.len()) };
        let body = lines.iter().map(|l| l.1.clone()).collect::<Vec<_>>().join("\n");
        let click = if base.is_empty() { String::new() } else if lines.len() == 1 { format!("{base}/#doc={first_doc}") } else { format!("{base}/#fristen") };
        let result = send(&u.notify_url, &title, &body, &click);
        let mut c = shared.lock().unwrap();
        match result {
            Ok(()) => {
                c.reload_if_changed();
                for (id, i) in &marks {
                    if let Some(f) = c.lib.doc_mut(*id).and_then(|d| d.deadlines.get_mut(*i)) {
                        f.reminded.push(u.name.clone());
                    }
                }
                c.log(format!("Erinnerung an {} geschickt ({} Frist(en))", u.name, marks.len()), false);
                c.save();
            }
            Err(e) => c.log(format!("Erinnerung an {} fehlgeschlagen: {e}", u.name), true),
        }
    }
}

/// Checks every 15 minutes; reminders go out from 8 o'clock on.
pub fn start(shared: Shared) {
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(60));
        if shared.lock().unwrap().stopped {
            break;
        }
        use chrono::Timelike;
        if chrono::Local::now().hour() >= 8 {
            run_once(&shared);
        }
        std::thread::sleep(Duration::from_secs(14 * 60));
    });
}
