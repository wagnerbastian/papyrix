# Weiterbearbeiten mit Craft Anything

Papyrix wurde mit Craft Anything gebaut. Änderungen beschreibst du dort einfach in normalen Worten;
der Builder ändert den Code, baut ihn und prüft, ob die App startet.

## Im bestehenden Projekt weitermachen

1. Craft Anything öffnen und das Projekt **„ich-nutze-derzeit-paperless-ngx-und“** wählen.
2. Den Wunsch in einem Satz oder ein paar Sätzen schreiben, zum Beispiel:
   - „Füge in der Dokumentansicht einen Knopf zum Drucken hinzu.“
   - „Beim Hochladen von Fotos vom Handy soll die Seite automatisch gerade gerückt werden.“
   - „Fehler: … (Fehlermeldung einfügen)“ – bei Fehlern hilft die genaue Meldung, gern mit Beispieldatei
     im Projektordner.
3. Der Builder arbeitet im Ordner `app/`, baut die App (`cargo build`) und macht zur Kontrolle ein
   Bildschirmfoto (`--screenshot`). Danach steht eine kurze Zusammenfassung da.
4. Ausprobieren, dann den neuen Stand ins Repository übernehmen (siehe unten) oder den Builder bitten:
   „Speichere den Stand in git und lade ihn hoch.“
   Hochladen (push) muss in den Freigaben des Projekts erlaubt sein („publish“), sonst wird es blockiert.

Tipps für gute Aufträge:

- Ein Wunsch pro Nachricht geht schneller und lässt sich leichter prüfen.
- Sagen, **wo** etwas hin soll (Browser-Oberfläche, Desktop-App oder beides) und **für wen**
  (alle, nur Verwalter).
- Bei Fehlern: was du gemacht hast, was passiert ist, was du erwartet hast.

## Ein neues Craft-Anything-Projekt aus dem Repository starten

Zum Beispiel auf einem anderen Rechner:

1. In Craft Anything ein neues Projekt anlegen.
2. Den Code in den Unterordner `app/` des Projekts holen:
   ```sh
   cd "<Projektordner>"
   git clone git@github.com:wagnerbastian/papyrix.git app
   ```
3. Im Auftrag dazuschreiben: „Der Code liegt schon in app/ – bitte daran weiterarbeiten.“
   Rust und die Werkzeuge aus [BAUEN.md](BAUEN.md) müssen auf dem Rechner installiert sein.

## Änderungen selbst in git übernehmen

Im Ordner `app/`:

```sh
git status                 # was hat sich geändert?
git add -A
git commit -m "Kurz beschreiben, was neu ist"
git push
```

Danach auf dem Server aktualisieren, siehe [SERVER.md](SERVER.md#8-aktualisieren).

## Was nie ins Repository gehört

Die `.gitignore` hält das schon draußen, trotzdem gut zu wissen:

- `einstellungen.json` / `verbindung.json` – enthalten KI-Schlüssel, Passwörter, SSO-Geheimnis
- `testrun/`, `shots/` – Testdaten und Bildschirmfotos der Prüfungen
- `target/` – Bauergebnisse (mehrere GB, werden jederzeit neu erzeugt)
- echte Dokumente aus der Ablage

## Überblick über den Code (für den Builder)

| Datei | Inhalt |
|---|---|
| `src/main.rs` | Start der Desktop-App, `--screenshot` |
| `src/bin/ablage-server.rs` | Start des Servers |
| `src/cli.rs` | Befehlszeile (`--add-user`, `--mcp`, `--storage`, `--addr`, `--config`) |
| `src/model.rs` | Datenmodell: Dokumente, Tags, Benutzer, Einstellungen, Speichern auf Platte, Einsortier-Vorlage |
| `src/engine.rs` | Verarbeitung im Hintergrund: Import, Texterkennung → KI-Zuordnung → Regeln → Einsortieren, Versionen |
| `src/ai.rs` | Aufrufe an den KI-Endpunkt (OpenAI-kompatibel, Mistral OCR, Bildmodell, Tesseract) |
| `src/server.rs` | HTTP-Server: Browser-Oberfläche, JSON-API, Uploads, Rechte, Speichergrenzen |
| `src/web/index.html` | die komplette Browser-Oberfläche (eine Datei, wird ins Programm eingebaut) |
| `src/pwa.rs` | installierbare Web-App (Manifest, Service Worker, Teilen vom Handy) |
| `src/mcp.rs` | MCP-Server (HTTP unter `/mcp` und stdio) mit Werkzeugen zum Suchen und Bearbeiten |
| `src/chat.rs` | KI-Chat über die eigenen Dokumente (nutzt die MCP-Werkzeuge) |
| `src/sso.rs` | Anmeldung per OpenID Connect, Übernahme der Profilangaben |
| `src/mail.rs` | E-Mail-Abruf (IMAP über TLS), Anhänge werden importiert |
| `src/backup.rs` | nächtliche Sicherung (rsync auf NAS oder Ordner) |
| `src/reminders.rs` | tägliche Erinnerungen an Fristen als Push-Nachricht (ntfy) |
| `src/remote.rs` | Desktop-App im Server-Modus: Verbindung und Abgleich mit dem Server |
| `src/ui.rs` | Desktop-Oberfläche (egui) |
| `src/zip.rs` | ZIP-Archive entpacken, erlaubte Dateitypen |

Prüfen nach Änderungen:

```sh
cargo build
cargo test --lib
./target/debug/ablage --screenshot shots/now.png
```
