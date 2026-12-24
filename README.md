<div align="center">

<img src="docs/screenshots/icon-128.png" alt="WindowKeeper-Symbol" width="96" height="96">

# WindowKeeper

**Merkt sich, wo Ihre Fenster liegen – und stellt sie wieder her.**

[![CI](https://github.com/Strugglechen1337/WindowKeeper/actions/workflows/ci.yml/badge.svg)](https://github.com/Strugglechen1337/WindowKeeper/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/Strugglechen1337/WindowKeeper)](https://github.com/Strugglechen1337/WindowKeeper/releases/latest)
[![Lizenz: MIT](https://img.shields.io/badge/Lizenz-MIT-blue.svg)](LICENSE)
![Plattform: Windows 10/11](https://img.shields.io/badge/Plattform-Windows%2010%2F11-0078D4)
![Rust](https://img.shields.io/badge/Rust-stable-orange)

</div>

<p align="center">
  <img src="docs/screenshots/overview-dark.png" alt="WindowKeeper: Übersicht im dunklen Modus" width="860">
</p>
<p align="center"><sub>Alle Screenshots in dieser README zeigen <b>Beispieldaten</b> (erfundene Fenster, Zeiten und Update-Status), keine Live-Aufnahme eines echten Rechners.</sub></p>

WindowKeeper ist eine kleine, **portable Windows-Tray-App**. Sie merkt sich Position, Größe, Zustand (normal/maximiert/minimiert) und Monitor Ihrer Anwendungsfenster und setzt sie nach dem Start oder Login automatisch wieder dorthin – praktisch bei Ultrawide- oder Mehrmonitor-Setups, an Docking-Stations oder wenn Windows nach dem Aufwachen alles durcheinandergewürfelt hat. Eine einzelne EXE, kein Installer, keine Registry-Einträge (außer dem optionalen Autostart).

> **English in short:** WindowKeeper is a portable Windows tray app (single EXE, no installer) that remembers window positions, sizes and monitors and restores them at startup or login. It supports multiple monitors with per-monitor DPI v2, can keep several named layouts and picks the one that matches the attached monitors when you dock or undock, puts windows back where they were after standby, has a Windows 11 style overview GUI (German, light/dark), and a self-updater that verifies a SHA256 checksum. It can optionally start the saved apps at login (on by default, can be turned off globally or per window). Screenshots below show sample data.

## Screenshots

Dunkel und hell werden automatisch nach der Windows-Einstellung gewählt. *(Beispieldaten)*

| Übersicht | Fenster |
| :---: | :---: |
| ![Übersicht, dunkel](docs/screenshots/overview-dark.png) | ![Fenster, dunkel](docs/screenshots/windows-dark.png) |
| ![Übersicht, hell](docs/screenshots/overview-light.png) | ![Fenster, hell](docs/screenshots/windows-light.png) |

| Einstellungen | Info |
| :---: | :---: |
| ![Einstellungen, dunkel](docs/screenshots/settings-dark.png) | ![Info, dunkel](docs/screenshots/info-dark.png) |
| ![Einstellungen, hell](docs/screenshots/settings-light.png) | ![Info, hell](docs/screenshots/info-light.png) |

<sub>Die Bilder zeigen die echte Oberfläche unter Windows; die Fenster darin sind frei erfunden. Neu erzeugen: siehe <a href="#screenshots-neu-erzeugen">Screenshots neu erzeugen</a>.</sub>

## Funktionen

- **Portabel:** eine einzelne `WindowKeeper.exe`, Daten im Ordner `data/` daneben.
- **Tray-App mit Autostart** (optional, per Schalter; schreibt nur `HKCU\...\Run`).
- **Layout bewusst speichern:** Sie legen mit *Layout jetzt speichern* fest, welcher Stand gilt. Es gibt kein automatisches Speichern, das einen guten Stand überschreiben könnte.
- **Mehrere Layouts:** z. B. eines fürs Büro, eines für zu Hause und eines für unterwegs. Umgeschaltet wird in der Übersicht oder im Tray-Menü.
- **An- und Abdocken:** Ändern sich die Monitore, wählt WindowKeeper das Layout, das mit diesen Monitoren gespeichert wurde, und ordnet die Fenster neu an (abschaltbar).
- **Standby:** Viele Monitore melden sich ab, wenn sie ausgehen, und Windows schiebt dann alles auf den übrigen Bildschirm. Nach dem Aufwachen kommen die Fenster dorthin zurück, wo sie waren, auch wenn Sie sie seit dem Speichern verschoben haben.
- **Rückgängig:** Das letzte Speichern, Aufräumen oder Löschen lässt sich zurücknehmen.
- **Automatisch wiederherstellen & optional Apps starten** beim Start/Login mit dem zuletzt gespeicherten Layout. Nicht laufende Apps aus dem Layout können automatisch zeitversetzt gestartet werden (global in den Einstellungen und pro Fenster unter *Fenster* schaltbar; System-Hosts und Systemwerkzeuge wie `explorer.exe`, Task-Manager oder Registrierungs-Editor werden übersprungen, ebenso Programme, die nur zusammen mit einer Datei oder Sitzung sinnvoll sind, etwa Skript-Interpreter oder Fernsitzungen). Apps, die sich beim Login selbst starten, werden nicht doppelt geöffnet: WindowKeeper wartet nach dem Login kurz, überlässt Apps aus dem Windows-Autostart Windows und prüft vor jedem Start erneut. Apps, die bereits ohne Fenster im Infobereich laufen, bleiben dort (Ausnahme: Browser, Outlook und Teams, deren Fenster wieder geöffnet wird).
- **Dauerhafte Beobachtung (optional, standardmäßig an):** Auch später am Tag geöffnete Fenster werden automatisch an ihren gespeicherten Platz gesetzt – inkl. Nachführung, falls Apps sich nach dem Start selbst verschieben.
- Fenster werden über *Pfad der EXE + Fensterklasse* erkannt (inkl. Normalisierung für Versions-Ordner wie `app-1.0.x` oder `WindowsApps`), bei generischen Klassen oder mehrdeutigen Treffern zusätzlich über den Titel.
- **Multi-Monitor und Per-Monitor-DPI v2.** Hängt derselbe Monitortyp an einem anderen Anschluss oder Dock, wird er wiedererkannt. Fehlt der gespeicherte Monitor ganz (z. B. Display abgesteckt), landet das Fenster vollständig sichtbar im Arbeitsbereich des Hauptmonitors.
- **Übersicht (GUI)** auf Deutsch im Windows-11-Stil, hell/dunkel automatisch.
- **Selbst-Updater** über GitHub Releases mit Pflicht-SHA256-Prüfung; installiert nie ohne Rückfrage.
- Ignoriert werden Tool-Fenster, verdeckte („cloaked“) Fenster, UWP-Geisterfenster, hängende oder unsichtbare Fenster sowie WindowKeeper selbst.

## Download und Installation

Das aktuelle Release finden Sie immer unter **[Releases → Latest](https://github.com/Strugglechen1337/WindowKeeper/releases/latest)**.

1. [`WindowKeeper.exe`](https://github.com/Strugglechen1337/WindowKeeper/releases/latest/download/WindowKeeper.exe) herunterladen (zur Prüfung zusätzlich [`WindowKeeper.exe.sha256`](https://github.com/Strugglechen1337/WindowKeeper/releases/latest/download/WindowKeeper.exe.sha256)).
   Auf **Windows on ARM** (z. B. Snapdragon X) stattdessen die native [`WindowKeeper-arm64.exe`](https://github.com/Strugglechen1337/WindowKeeper/releases/latest/download/WindowKeeper-arm64.exe) mit [`WindowKeeper-arm64.exe.sha256`](https://github.com/Strugglechen1337/WindowKeeper/releases/latest/download/WindowKeeper-arm64.exe.sha256).
2. Die EXE in einen **beschreibbaren Ordner** legen (z. B. `C:\Tools\WindowKeeper\`).
3. Starten und im **Infobereich der Taskleiste** nachsehen (ggf. hinter dem Pfeil „Ausgeblendete Symbole“). Beim ersten Start erscheint ein Hinweis.

Entwicklungsstände ohne Release liegen weiterhin als Artefakt **`WindowKeeper`** auf dem Tab [Actions](https://github.com/Strugglechen1337/WindowKeeper/actions/workflows/ci.yml) (GitHub-Login nötig).

Die EXE ist nicht code-signiert; Windows SmartScreen kann deshalb beim ersten Start warnen.

## Benutzung

- **Öffnen:** Linksklick (oder Doppelklick) auf das Tray-Symbol oder im Rechtsklick-Menü **Übersicht öffnen**. Ist das Fenster schon offen, wird es nur nach vorn geholt.
- **Schließen:** Das Schließen des Fensters beendet WindowKeeper **nicht** – die App läuft im Tray weiter. Beenden geht nur über das Tray-Menü.
- **Übersicht:** Status, maßstäbliche Vorschau des gespeicherten Layouts auf den angeschlossenen Monitoren, Zeitpunkt der letzten Speicherung/Wiederherstellung, Schaltflächen *Layout speichern* / *Layout wiederherstellen*. Oben stehen Ihre Layouts: Ein Klick auf einen Namen schaltet um und ordnet die Fenster an, *+* speichert die aktuellen Positionen als neues Layout. Gehört das aktive Layout zu anderen Monitoren, fragt WindowKeeper vor dem Speichern, ob Sie ein neues anlegen oder es überschreiben möchten.
- **Fenster:** Liste aller gemerkten Fenster (Programmsymbol und -name, Titel, Monitor, Position/Größe oder Zustand) mit Suche. *Aufräumen* zeigt Einträge, zu denen kein Fenster mehr offen ist, getrennt nach laufenden und geschlossenen Apps; entfernt wird erst nach Ihrer Auswahl. Pro Eintrag:
  - **Jetzt wiederherstellen** setzt nur dieses Fenster zurück (läuft das Programm nicht, erscheint ein Hinweis – es wird nichts gestartet).
  - **Ignorieren** lässt den Eintrag in der Liste (abgeblendet), aber er wird beim automatischen Wiederherstellen, bei *Layout wiederherstellen* und beim Speichern übersprungen bzw. nicht verändert.
  - **Mitstarten** legt fest, ob die App beim Start von WindowKeeper geöffnet wird (gilt für alle Fenster der App).
  - **Löschen** entfernt den Eintrag nach Rückfrage. Ist das Fenster noch geöffnet, wird es beim nächsten Speichern erneut gemerkt – zum dauerhaften Ausschließen *Ignorieren* nutzen.
- **Einstellungen:** Autostart, Apps beim Start öffnen, Beobachtung später Fenster, Reaktion auf Monitorwechsel, Update-Prüfung beim Start. Änderungen werden sofort in `data/config.toml` gespeichert.
- **Info:** Version, GitHub-Link, Lizenz und *Nach Updates suchen* (Installation nur nach Rückfrage, SHA256-Prüfung Pflicht).

### Tray-Menü

| Eintrag | Wirkung |
| --- | --- |
| Übersicht öffnen | Öffnet die Oberfläche (auch per Linksklick auf das Symbol) |
| Layout jetzt speichern | Speichert alle aktuellen Fensterpositionen; dieser Stand wird beim Start wiederhergestellt |
| Layout jetzt wiederherstellen | Setzt gespeicherte Positionen sofort um |
| Layout wechseln | Schaltet auf ein anderes Layout um (nur bei mehreren Layouts sichtbar) |
| Mit Windows starten an/aus | Setzt/entfernt den Autostart-Eintrag |
| Nach Updates suchen | Prüft sofort auf eine neue Version |
| Beenden | Beendet WindowKeeper |

Ist noch kein Layout gespeichert, passiert beim Wiederherstellen nichts (es erscheint nur ein kurzer Hinweis).

## Portabel: der Ordner `data/`

Alle Einstellungen und Daten liegen im Ordner `data/` **neben der EXE** (wird beim ersten Start angelegt):

| Datei | Inhalt |
| --- | --- |
| `data/config.toml` | Einstellungen (TOML) |
| `data/layout.json` | Gespeicherte Fensterlayouts (inkl. Ignorieren-Markierung und Stand vor der letzten Änderung) |
| `data/state.json` | Zeitpunkt der letzten Speicherung/Wiederherstellung |
| `data/windowkeeper.log` | Logdatei (auf ca. 512 KB begrenzt, rotiert nach `.log.1`) |

Nichts wird unter `%APPDATA%` abgelegt. Ist der EXE-Ordner nicht beschreibbar, weicht WindowKeeper als Notlösung auf den Temp-Ordner aus (im Log vermerkt). Zum „Deinstallieren“ genügt es, die EXE und den Ordner `data/` zu löschen (vorher den Autostart ausschalten).

### Einstellungen (`data/config.toml`)

```toml
launch_on_start = true        # gespeicherte Apps beim Start automatisch öffnen
watch_always = true           # neu öffnende Fenster dauerhaft beobachten
restore_watch_minutes = 10    # falls watch_always = false: Beobachtungsdauer nach Start (0 = aus)
follow_monitors = true        # beim An- und Abdocken das passende Layout, nach dem Standby die vorherigen Plätze
check_updates_on_start = true # beim Start höchstens einmal täglich nach Updates suchen
last_update_check = 0         # wird automatisch gepflegt
first_run_done = false        # wird automatisch gepflegt
```

## Autostart

„Mit Windows starten an/aus“ schreibt den Wert `WindowKeeper` unter
`HKCU\Software\Microsoft\Windows\CurrentVersion\Run` (Pfad zur aktuellen EXE, in Anführungszeichen). Das ist die **einzige** Stelle, an der WindowKeeper die Registry benutzt. Verschieben Sie die EXE, wird der Pfad beim nächsten Start automatisch korrigiert, sofern der Autostart aktiv ist.

## Updates

- Beim Start prüft WindowKeeper höchstens **einmal pro Tag** auf eine neuere Version (ohne Internet, etwa weil das WLAN noch fehlt, versucht er es später erneut); „Nach Updates suchen“ prüft immer.
- Es wird das Windows-Programm aus dem neuesten GitHub-Release geladen und gegen die veröffentlichte SHA256-Prüfsumme (`WindowKeeper.exe.sha256`) verifiziert. **Fehlt die Prüfsumme oder passt sie nicht, wird abgebrochen.**
- Installiert wird **nie ohne Rückfrage** (Windows-Dialog auf Deutsch).
- Ablauf: Die laufende EXE wird zu `WindowKeeper.exe.old` umbenannt, die neue an ihre Stelle gelegt und neu gestartet; die `.old`-Datei wird beim nächsten Start gelöscht. Offene Fenster bleiben dabei, wo sie sind. Startet die neue Version nicht (z. B. weil ein Virenscanner oder eine Firmenrichtlinie sie blockiert), kommt die bisherige automatisch zurück.

## FAQ und Einschränkungen

- **Fenster mit Administratorrechten werden nicht erfasst.** Das geht nur, wenn WindowKeeper ebenfalls erhöht läuft.
- **Die Oberfläche braucht OpenGL 2.0** (praktisch jeder Grafiktreiber, aber nicht in jeder Remote-/VM-Sitzung). Ohne läuft WindowKeeper im Tray weiter und meldet das.
- **UWP-Apps** und manche andere Programme positionieren sich nach dem Start selbst und ignorieren die Wiederherstellung.
- **Programme werden nur beim Start von WindowKeeper geöffnet** (abschaltbar, global und pro Fenster). *Layout wiederherstellen* startet nichts.
- **Ignorieren oder Löschen?** *Ignorieren* schließt ein Fenster dauerhaft von Speichern und Wiederherstellen aus. *Löschen* entfernt nur den Eintrag; ein noch offenes Fenster wird beim nächsten Speichern wieder aufgenommen.
- **An- und Abdocken:** Damit WindowKeeper das richtige Layout findet, speichern Sie es einmal mit den jeweiligen Monitoren. Gibt es für die angeschlossenen Monitore kein passendes Layout, bleibt alles, wie Windows es angeordnet hat. Minimierte Fenster bleiben dabei minimiert, geöffnete offen, und Vollbild wird nicht angetastet.
- **Standby oder Abdocken?** Nach dem Aufwachen wartet WindowKeeper bis zu acht Sekunden auf fehlende Monitore, bevor er das Layout für die übrigen wählt. Fenster im Infobereich oder auf anderen virtuellen Desktops folgen, sobald sie wieder zu sehen sind.
- Gespeichert wird nur auf Wunsch, ein Verschieben durch Windows (z. B. nach dem Abstecken eines Monitors) ändert das gespeicherte Layout also nicht.

## Aus dem Quellcode bauen

Voraussetzung: [Rust](https://rustup.rs) (stable, Edition 2021).

```powershell
git clone https://github.com/Strugglechen1337/WindowKeeper.git
cd WindowKeeper
cargo build --release
# Ergebnis: target\release\windowkeeper.exe

# Native ARM64-Version (Windows on ARM), auch per Cross-Build von x64 aus möglich:
rustup target add aarch64-pc-windows-msvc
cargo build --release --target aarch64-pc-windows-msvc
# Ergebnis: target\aarch64-pc-windows-msvc\release\windowkeeper.exe
```

Die Logik (Fenster-Matching, Monitor-Fallback, Versionsvergleich, Konfiguration, Updater-Parser) ist plattformunabhängig und lässt sich auch unter Linux testen:

```bash
cargo test
cargo fmt --check
cargo clippy --all-targets -- -D warnings
```

Die Tray-App selbst baut nur unter Windows. Die CI (`.github/workflows/ci.yml`) lädt die gebaute EXE zusätzlich als Artefakt `WindowKeeper` hoch. Ein Release entsteht, wenn ein Tag `vX.Y.Z` gepusht wird; der Workflow baut x64 und nativ ARM64 (Runner `windows-11-arm`) und lädt `WindowKeeper.exe`, `WindowKeeper-arm64.exe` sowie die jeweilige `.sha256` hoch. Der Selbst-Updater wählt automatisch die Datei zur eigenen Architektur.

### Screenshots neu erzeugen

Das optionale Feature `screenshots` rendert die Oberfläche mit erfundenen Beispieldaten nach `docs/screenshots/`:

```powershell
cargo run --example export_screenshots --features screenshots
```

Unter Linux (X11) geht das mit `scripts/export_screenshots.sh`, dort allerdings mit Ersatzschrift und Platzhaltersymbolen.

Der Windows-Build ist davon unberührt (das Feature ist standardmäßig aus und nur für Beispiel `export_screenshots` gedacht).

## Lizenz

[MIT](LICENSE) – Copyright (c) 2026 Strugglechen1337
