//! Command line of the server program (also understood by the desktop program).

use crate::engine::{self, Core};
use crate::model::{Settings, User};

pub fn arg_value(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1).cloned())
}

pub const SERVER_HELP: &str = "Papyrix-Server (ablage-server) – Dokumentenarchiv für den Linux-Server\n\n\
ablage-server [--addr 0.0.0.0:8800] [--storage /srv/ablage] [--config DATEI]\n\
\x20   startet den Server: Browser-Oberfläche, Schnittstelle für die Desktop-App und MCP (/mcp)\n\
ablage-server --add-user NAME PASSWORT [--admin]\n\
\x20   legt ein Familienmitglied an (der erste Benutzer wird Verwalter)\n\
ablage-server --mcp [--user NAME]\n\
\x20   MCP über stdio (nur lesen), z. B. per SSH\n";

/// Handles server commands. Returns false when nothing matched (desktop program then opens its window).
pub fn run(args: &[String], server_by_default: bool) -> bool {
    let has = |n: &str| args.iter().any(|a| a == n);
    if let Some(c) = arg_value(args, "--config") {
        std::env::set_var("ABLAGE_CONFIG", c);
    }
    if server_by_default && (has("--help") || has("-h")) {
        print!("{SERVER_HELP}");
        return true;
    }
    let mut settings = Settings::load();
    if let Some(s) = arg_value(args, "--storage") {
        settings.storage_dir = s;
    }
    if let Some(a) = arg_value(args, "--addr") {
        settings.server_addr = a;
    }

    if let Some(i) = args.iter().position(|a| a == "--add-user") {
        let (Some(name), Some(pw)) = (args.get(i + 1), args.get(i + 2)) else {
            eprintln!("Aufruf: ablage-server --add-user NAME PASSWORT [--admin]");
            std::process::exit(2);
        };
        let admin = has("--admin") || settings.users.is_empty();
        settings.users.retain(|u| !u.name.eq_ignore_ascii_case(name));
        let u = User::new(name, pw, admin);
        println!("Benutzer „{}“ angelegt ({}).", u.name, if admin { "Verwalter" } else { "Mitglied" });
        settings.users.push(u);
        if let Err(e) = settings.save() {
            eprintln!("Speichern fehlgeschlagen: {e}");
            std::process::exit(1);
        }
        return true;
    }

    if has("--mcp") {
        let core = Core::new(settings).shared();
        crate::mcp::run_stdio(core, arg_value(args, "--user"));
        return true;
    }

    if server_by_default || has("--server") {
        let _ = settings.save();
        let core = Core::new(settings).shared();
        engine::start_worker(core.clone());
        crate::mail::start_poller(core.clone());
        crate::backup::start_scheduler(core.clone());
        crate::reminders::start(core.clone());
        match crate::server::start(core.clone()) {
            Ok(r) => {
                println!("Papyrix-Server läuft: http://{}  (Desktop-App und Browser verbinden sich hierhin, MCP: /mcp)", r.addr);
                let users = core.lock().unwrap().settings.users.len();
                if users == 0 {
                    println!("Hinweis: noch kein Benutzer – Zugang ist offen. Anlegen mit: ablage-server --add-user NAME PASSWORT --admin");
                }
                loop {
                    std::thread::park();
                }
            }
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
    }
    false
}
