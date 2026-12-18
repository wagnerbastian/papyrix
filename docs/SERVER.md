# Auf einem Linux-Server betreiben

Diese Anleitung richtet Papyrix als Dienst (systemd) ein, hinter einem Webserver mit HTTPS.
Beispielhaft für Debian/Ubuntu; auf anderen Distributionen heißen nur die Pakete anders.

Übersicht:

```
Browser / Handy / Desktop-App / KI-Assistent (MCP)
          │  https://papyrix.example.de
          ▼
  Caddy oder nginx  (HTTPS, Port 443)
          │  http://127.0.0.1:8800
          ▼
  ablage-server  (Dienst-Benutzer „papyrix“)
          │
          ▼
  /var/lib/papyrix/  ── einstellungen.json  (Einstellungen, Benutzer, Schlüssel)
                     └─ archiv/             (Dokumente, Bibliothek, Vorschaubilder)
```

## 1. Programm bauen und installieren

Auf dem Server (siehe [BAUEN.md](BAUEN.md) für Rust und Compiler):

```sh
sudo apt install build-essential pkg-config git poppler-utils rsync
git clone git@github.com:wagnerbastian/papyrix.git
cd papyrix
cargo build --release --bin ablage-server

sudo install -D -m 755 target/release/ablage-server /opt/papyrix/ablage-server
```

## 2. Dienst-Benutzer und Ordner

```sh
sudo useradd --system --home /var/lib/papyrix --shell /usr/sbin/nologin papyrix
sudo install -d -o papyrix -g papyrix -m 750 /var/lib/papyrix /var/lib/papyrix/archiv
```

## 3. Ersten Verwalter anlegen

```sh
sudo -u papyrix /opt/papyrix/ablage-server \
  --config /var/lib/papyrix/einstellungen.json \
  --storage /var/lib/papyrix/archiv \
  --add-user Bastian 'ein-langes-passwort' --admin
```

Tipp: Mit einem Leerzeichen vor dem Befehl landet das Passwort in den meisten Shells nicht im Verlauf.
Das Passwort lässt sich später in der Browser-Oberfläche ändern.

## 4. systemd-Dienst

Die Vorlage liegt in [`deploy/papyrix.service`](../deploy/papyrix.service):

```sh
sudo cp deploy/papyrix.service /etc/systemd/system/papyrix.service
sudo systemctl daemon-reload
sudo systemctl enable --now papyrix
sudo systemctl status papyrix
journalctl -u papyrix -f          # Meldungen live ansehen
```

Der Dienst lauscht nur auf `127.0.0.1:8800`. Von außen erreichbar wird er erst über den Webserver (Schritt 5).
Wer ihn ohne Webserver im Heimnetz nutzen will, ändert in der Dienstdatei `--addr 127.0.0.1:8800`
auf `--addr 0.0.0.0:8800` – dann aber ohne HTTPS (kein SSO, keine installierbare App auf dem Handy).

## 5. HTTPS mit Caddy (einfachste Variante)

Caddy holt das Zertifikat selbst. Voraussetzung: Die Domain zeigt auf den Server, Ports 80 und 443 sind offen.

```sh
sudo apt install caddy
sudo cp deploy/Caddyfile /etc/caddy/Caddyfile   # Domain darin anpassen
sudo systemctl reload caddy
```

### Alternative: nginx

Vorlage: [`deploy/nginx-papyrix.conf`](../deploy/nginx-papyrix.conf). Wichtig ist
`client_max_body_size` – sonst lehnt nginx größere Uploads und ZIP-Archive mit Fehler 413 ab.
Zertifikat z. B. mit `certbot --nginx -d papyrix.example.de`.

## 6. Einrichten in der Browser-Oberfläche

`https://papyrix.example.de` öffnen, als Verwalter anmelden, dann unter **Verwaltung**:

1. **KI & Texterkennung**: Adresse (z. B. `https://api.mistral.ai/v1`), Schlüssel und Modelle eintragen,
   Texterkennung „OCR-Endpunkt“ (Mistral OCR) oder „Bildmodell“ wählen.
2. **Familie & Speicher**: weitere Personen anlegen, Rollen und Speichergrenzen vergeben.
3. Optional **Anmeldung (SSO)** mit OpenID Connect (z. B. Authentik, Keycloak, Pocket ID):
   „Adresse von Papyrix“ auf `https://papyrix.example.de` setzen, beim Anbieter als Weiterleitungsadresse
   `https://papyrix.example.de/api/sso/callback` eintragen, Scopes `openid profile email`
   (für Gruppen zusätzlich `groups`). Vorname, Nachname, Bild usw. werden bei jeder Anmeldung übernommen.
4. Optional **E-Mail** (Abruf per IMAP über TLS, Port 993) und **Sicherung** (NAS über rsync oder ein Ordner).

Alle Einstellungen landen in `/var/lib/papyrix/einstellungen.json`. Die Datei enthält Schlüssel und
Passwörter: nicht weitergeben, nicht ins Git-Repository legen.

### Ablage pro Benutzer

Dokumente mit Besitzer landen im Speicherordner unter `_benutzer/konto-<name>/`. Darin liegen
der Eingang, die nach Vorlage einsortierten Dateien, frühere Fassungen und der Papierkorb.
Freigaben in Papyrix ändern den Speicherort nicht. Dokumente ohne Besitzer liegen weiterhin
in der gemeinsamen Ablage.

Beim Start übernimmt Papyrix vorhandene Dateien anhand ihres eingetragenen Besitzers. Die
Ordnerstruktur aus der Ablagevorlage bleibt darunter erhalten. Für direkten Zugriff über ein
Netzlaufwerk gelten die dort eingerichteten Ordnerberechtigungen.

## 7. Desktop-App und KI-Assistenten verbinden

- **Desktop-App**: unter „Verbindung, Familie & MCP“ die Server-Adresse, den Namen und das Passwort
  eingeben (bei SSO-Konten statt des Passworts den persönlichen Schlüssel aus „Mein Bereich“).
- **MCP über HTTP**: Adresse `https://papyrix.example.de/mcp`, Kopfzeile
  `Authorization: Bearer <persönlicher Schlüssel>` (steht in „Mein Bereich“).
- **MCP über SSH** (nur lesen):
  `ssh server sudo -u papyrix /opt/papyrix/ablage-server --config /var/lib/papyrix/einstellungen.json --mcp --user Bastian`

## 8. Aktualisieren

```sh
cd papyrix
git pull
cargo build --release --bin ablage-server
sudo install -m 755 target/release/ablage-server /opt/papyrix/ablage-server
sudo systemctl restart papyrix
```

Einstellungen und Dokumente bleiben dabei unverändert. Vorher eine Sicherung machen schadet nie.

## 9. Sichern

Alles Wichtige liegt in `/var/lib/papyrix/`. Entweder die eingebaute nächtliche Sicherung nutzen
(Verwaltung → Sicherung) oder den Ordner mit dem eigenen Backup-Werkzeug sichern.
Wiederherstellen = Ordner zurückkopieren, Besitzer `papyrix` setzen, Dienst neu starten.

## Fehlersuche

| Problem | Lösung |
|---|---|
| Dienst startet nicht | `journalctl -u papyrix -n 50` ansehen; oft ist Port 8800 belegt oder der Ordner gehört nicht `papyrix` |
| Upload bricht mit 413 ab | `client_max_body_size` in nginx erhöhen |
| Keine Vorschaubilder, PDFs ohne Text | `poppler-utils` installieren, Dienst neu starten |
| SSO meldet falsche Weiterleitung | „Adresse von Papyrix“ und die Adresse beim Anbieter müssen exakt gleich sein (mit `https://`) |
| `GLIBC_2.xx not found` | auf dem Server selbst bauen (siehe [BAUEN.md](BAUEN.md)) |
