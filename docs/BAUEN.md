# Bauen

Papyrix ist in Rust geschrieben und besteht aus zwei Programmen aus demselben Quellcode:

| Programm | Wofür | Braucht zur Laufzeit |
|---|---|---|
| `ablage-server` | Server mit Browser-Oberfläche, API für die Desktop-App, MCP | nur die C-Standardbibliothek (glibc) und die Hilfsprogramme unten |
| `ablage` | Desktop-App (Fenster mit egui) | zusätzlich Grafik- und Fensterbibliotheken des Systems |

## Was man braucht

### 1. Rust

Am einfachsten über [rustup](https://rustup.rs):

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
rustup update stable
```

Getestet wurde mit Rust 1.100. Ältere Versionen können an den aktuellen Abhängigkeiten
(eframe 0.38) scheitern, dann hilft `rustup update`.

### 2. Compiler und Werkzeuge des Systems

Ein C-Compiler wird für die Verschlüsselungsbibliothek (`ring`) gebraucht.

Debian / Ubuntu:

```sh
sudo apt install build-essential pkg-config git
```

Fedora:

```sh
sudo dnf install gcc make pkgconf-pkg-config git
```

### 3. Nur für die Desktop-App (Laufzeit)

Fenster, Schrift und Grafik werden beim Start nachgeladen. Auf einem normalen Linux-Desktop ist das schon da;
auf einem minimalen System:

```sh
sudo apt install libxkbcommon0 libwayland-client0 libx11-6 libxcursor1 libxrandr2 libxi6 libgl1 fontconfig
```

Für Datei-Dialoge nutzt die App das XDG-Desktop-Portal, das jede übliche Desktop-Umgebung mitbringt.

### 4. Hilfsprogramme (Server und lokaler Betrieb)

| Programm | Paket (Debian/Ubuntu) | Wofür | Pflicht? |
|---|---|---|---|
| `pdftotext`, `pdftoppm` | `poppler-utils` | Textebene von PDFs lesen, Vorschaubilder, PDF-Seiten für Bildmodelle | dringend empfohlen |
| `tesseract` | `tesseract-ocr tesseract-ocr-deu` | Texterkennung ohne KI-Dienst (Modus „lokal“) | optional |
| `rsync` | `rsync` | nächtliche Sicherung auf ein NAS | nur mit Sicherung |

```sh
sudo apt install poppler-utils rsync
```

## Bauen

Im Projektordner (dort, wo `Cargo.toml` liegt):

```sh
cargo build --release                      # beide Programme
cargo build --release --bin ablage-server  # nur der Server (z. B. direkt auf dem Server)
cargo build --release --bin ablage         # nur die Desktop-App
```

Die fertigen Programme liegen in `target/release/`. Der erste Bau lädt die Abhängigkeiten
und dauert einige Minuten; danach geht es schnell.

Tests laufen mit:

```sh
cargo test --lib
```

## Programme auf einen anderen Rechner kopieren

`ablage-server` braucht nur die glibc. Am sichersten baut man auf derselben (oder einer älteren)
Distribution wie der Zielrechner, sonst kann beim Start ein Fehler wie `GLIBC_2.xx not found` kommen.
Dann entweder direkt auf dem Server bauen oder in einem Container mit dem gleichen System.

## Nützliche Schalter

| Aufruf / Variable | Wirkung |
|---|---|
| `--config DATEI` oder `ABLAGE_CONFIG=DATEI` | andere Einstellungsdatei statt `~/.config/ablage/einstellungen.json` |
| `--storage ORDNER` | Ablage-Ordner (Dokumente und Bibliothek) |
| `--addr 0.0.0.0:8800` | Adresse und Port des Servers |
| `ablage --screenshot bild.png` | Desktop-App starten, ~120 Bilder zeichnen, Bildschirmfoto speichern und beenden (für automatische Prüfungen) |
| `ablage --server` | die Desktop-App als Server starten (wie `ablage-server`) |
