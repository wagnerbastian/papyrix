# Papyrix

Persönliches Dokumentenarchiv für die Familie: hochladen, auf dem eigenen Server ablegen, Texterkennung (OCR),
automatische Tags, Korrespondenten und Dokumenttypen, Einsortieren nach Vorlage – über einen frei wählbaren
KI-Endpunkt (z. B. Mistral, jede OpenAI-kompatible Schnittstelle) und mit MCP-Zugang für KI-Assistenten.

## Funktionen

- Upload per Browser, Desktop-App, Handy (installierbare Web-App mit „Teilen“), E-Mail-Abruf, ZIP-Archive und Ordner
- Texterkennung: Textebene der PDF, Mistral OCR, ein Bildmodell oder lokal mit Tesseract
- KI ordnet zu: Titel, Datum, Tags, Korrespondent, Dokumenttyp, Fristen, Zusammenfassung
- Regeln und Einsortieren in Ordner nach Vorlage (z. B. `{korrespondent}/{jahr}/{titel}`)
- Versionen, Duplikaterkennung, Papierkorb
- Familie: eigene Konten, private oder geteilte Dokumente, Speichergrenzen, Anmeldung per SSO (OpenID Connect)
- KI-Chat über die eigenen Dokumente, MCP-Server für Claude & Co.
- Nächtliche Sicherung (NAS oder Ordner), Erinnerungen an Fristen

## Bestandteile

- **`ablage-server`** – das Serverprogramm (Linux): Browser-Oberfläche, Schnittstelle für die Desktop-App,
  MCP unter `/mcp`, E-Mail-Abruf, Sicherungen, Erinnerungen, SSO.
- **`ablage`** – die Desktop-App (egui), arbeitet lokal oder verbunden mit dem Server.

## Dokumentation

| Anleitung | Inhalt |
|---|---|
| [docs/BAUEN.md](docs/BAUEN.md) | Was man zum Bauen braucht (Rust, Pakete, Hilfsprogramme) und wie man baut |
| [docs/SERVER.md](docs/SERVER.md) | Betrieb auf einem Linux-Server: systemd-Dienst, HTTPS mit Caddy oder nginx, Einrichtung, Updates, Sicherung |
| [docs/CRAFT-ANYTHING.md](docs/CRAFT-ANYTHING.md) | Weiterbearbeiten mit Craft Anything, Änderungen in git übernehmen, Überblick über den Code |
| [deploy/](deploy/) | Vorlagen: `papyrix.service` (systemd), `Caddyfile`, `nginx-papyrix.conf` |

## Schnellstart

```sh
cargo build --release
./target/release/ablage-server --add-user NAME PASSWORT --admin   # ersten Verwalter anlegen
./target/release/ablage-server --addr 0.0.0.0:8800 --storage ~/Ablage
```

Dann `http://<rechner>:8800` im Browser öffnen. Für den Dauerbetrieb mit HTTPS siehe [docs/SERVER.md](docs/SERVER.md).

## Einstellungen

Einstellungen (KI-Endpunkt, Schlüssel, Benutzer) liegen in `~/.config/ablage/einstellungen.json`
(beim Server-Dienst in `/var/lib/papyrix/einstellungen.json`) und gehören **nicht** ins Repository.
