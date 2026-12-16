# Papyrix

Persönliches Dokumentenarchiv für die Familie: hochladen, auf dem eigenen Server ablegen, Texterkennung (OCR),
automatische Tags, Korrespondenten und Dokumenttypen, Einsortieren nach Vorlage – über einen frei wählbaren
KI-Endpunkt (z. B. Mistral, jede OpenAI-kompatible Schnittstelle) und mit MCP-Zugang für KI-Assistenten.

## Bestandteile

- **`ablage-server`** – das Serverprogramm (Linux): Browser-Oberfläche, Schnittstelle für die Desktop-App,
  MCP unter `/mcp`, E-Mail-Abruf, Sicherungen, Erinnerungen, Anmeldung per SSO (OpenID Connect).
- **`ablage`** – die Desktop-App (egui), arbeitet lokal oder verbunden mit dem Server.

## Bauen

```sh
cargo build --release
```

Die Programme liegen danach in `target/release/`.

## Server starten

```sh
ablage-server --add-user NAME PASSWORT --admin   # ersten Verwalter anlegen
ablage-server --addr 0.0.0.0:8800 --storage /srv/ablage
```

Weitere Aufrufe: `ablage-server --help`. Für PDFs ohne Textebene und Vorschaubilder werden `pdftotext` und
`pdftoppm` (Paket *poppler-utils*) gebraucht, für lokale Texterkennung optional `tesseract`.

## Einstellungen

Einstellungen (KI-Endpunkt, Schlüssel, Benutzer) liegen in `~/.config/ablage/einstellungen.json` und gehören
**nicht** ins Repository.
