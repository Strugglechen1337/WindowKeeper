//! Renders the real overview GUI with clearly fake *sample data* and saves
//! PNG screenshots (dark + light, all four pages) for the README.
//!
//! Needs the `screenshots` feature. Runs on Windows (real fonts and icons, used
//! for the README) and on Linux with an X display and OpenGL (see
//! `scripts/export_screenshots.sh`, which starts Xvfb):
//!
//! ```text
//! cargo run --example export_screenshots --features screenshots --release [OUT_DIR]
//! ```
//!
//! Nothing here is measured on a real machine: the windows, times and the
//! update status are made up, and the GUI shows a "Beispieldaten" marker.

use eframe::egui::{self, ThemePreference};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windowkeeper::config::SettingsEdit;
use windowkeeper::geometry::{MonitorDesc, MonitorRef, Placement, Rect, ShowState};
use windowkeeper::gui::demo::{DemoPage, DemoView};
use windowkeeper::layout::Entry;
use windowkeeper::matching::Identity;
use windowkeeper::ui_model::{days_from_civil, Bridge, UpdateStatus};

const WINDOW_SIZE: [f32; 2] = [1000.0, 680.0];
/// Frames to let layout, fonts and textures settle before the screenshot.
const WARMUP_FRAMES: u32 = 8;
/// Time for the program icons, which are loaded in the background.
const WARMUP_TIME: Duration = Duration::from_millis(600);
const PAGES: [(DemoPage, &str); 4] = [
    (DemoPage::Overview, "overview"),
    (DemoPage::Windows, "windows"),
    (DemoPage::Settings, "settings"),
    (DemoPage::Info, "info"),
];
const THEMES: [(ThemePreference, &str); 2] = [
    (ThemePreference::Dark, "dark"),
    (ThemePreference::Light, "light"),
];

/// Fixed demo time (2026-11-26, local time Europe/Berlin = UTC+1).
fn demo_time(h: i64, m: i64, s: i64) -> u64 {
    (days_from_civil(2026, 11, 26) * 86_400 + h * 3600 + m * 60 + s - 3600) as u64
}

/// Sample data: a 3440x1440 ultrawide with a 40 px taskbar and a second monitor.
fn demo_bridge() -> Arc<Bridge> {
    let monitor = |n: i32, x: i32, w: i32, h: i32| MonitorDesc {
        device_id: format!("DEMO{n}"),
        gdi_name: format!("\\\\.\\DISPLAY{n}"),
        adapter: "Beispiel".into(),
        rect: Rect::new(x, 0, w, h),
        work: Rect::new(x, 0, w, h - 40),
        dpi: 96,
        primary: n == 1,
    };
    let monitors = vec![monitor(1, 0, 3440, 1440), monitor(2, 3440, 1920, 1200)];
    let entry = |exe: &str, title: &str, on: usize, state: ShowState, rect: Rect| Entry {
        identity: Identity {
            exe_path: exe.into(),
            class_name: "Demo".into(),
            title: title.into(),
        },
        placement: Placement {
            state,
            restore_maximized: false,
            rect,
            monitor: MonitorRef::from_desc(&monitors[on]),
        },
        ignored: false,
        launch: true,
    };
    // Programs every Windows has, so that their real icons can be shown.
    let edge = "C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe";
    let normal = ShowState::Normal;
    let mut entries = vec![
        entry(
            edge,
            "Startseite – Microsoft Edge",
            0,
            normal,
            Rect::new(0, 0, 1500, 1400),
        ),
        entry(
            "C:\\Windows\\System32\\notepad.exe",
            "Einkaufsliste – Editor",
            0,
            normal,
            Rect::new(1500, 0, 1100, 1400),
        ),
        entry(
            "C:\\Windows\\explorer.exe",
            "Dokumente",
            0,
            normal,
            Rect::new(2600, 0, 840, 700),
        ),
        entry(
            "C:\\Windows\\System32\\charmap.exe",
            "Zeichentabelle",
            0,
            normal,
            Rect::new(2600, 700, 840, 700),
        ),
        entry(
            edge,
            "Kalender – Microsoft Edge",
            1,
            ShowState::Maximized,
            Rect::new(3600, 100, 1200, 900),
        ),
    ];
    entries[3].ignored = true;
    let bridge = Bridge::new(|| {});
    bridge.update(|s| {
        s.settings = SettingsEdit {
            launch_on_start: true,
            watch_always: true,
            restore_watch_minutes: 10,
            follow_monitors: true,
            check_updates_on_start: true,
        };
        s.autostart = true;
        s.watching = true;
        s.last_save_at = demo_time(9, 12, 40);
        s.last_restore_at = demo_time(8, 41, 12);
        s.last_update_check = demo_time(8, 41, 30);
        s.update = UpdateStatus::UpToDate;
        s.layouts = ["Büro", "Zuhause", "Unterwegs"].map(String::from).to_vec();
        s.entries = entries;
        s.monitors = monitors;
    });
    bridge
}

struct Step {
    theme: ThemePreference,
    page: DemoPage,
    file: PathBuf,
}

struct Driver {
    view: DemoView,
    steps: Vec<Step>,
    idx: usize,
    frames: u32,
    since: Instant,
    requested: bool,
    /// Number of finished screenshots (saved or failed).
    done: Arc<AtomicUsize>,
    errors: Arc<Mutex<Vec<String>>>,
}

impl eframe::App for Driver {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let Some(step) = self.steps.get(self.idx) else {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        };
        if self.frames == 0 {
            ctx.set_theme(step.theme);
            self.view.set_page(step.page);
            self.since = Instant::now();
            self.requested = false;
        }
        eframe::App::ui(&mut self.view, ui, frame);
        self.frames += 1;
        if !self.requested && self.frames >= WARMUP_FRAMES && self.since.elapsed() >= WARMUP_TIME {
            self.requested = true;
            let file = step.file.clone();
            let done = self.done.clone();
            let errors = self.errors.clone();
            ctx.request_screenshot(move |img| {
                if let Err(e) = save_png(&file, &img) {
                    errors
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(format!("{}: {e}", file.display()));
                }
                done.fetch_add(1, Ordering::SeqCst);
            });
        }
        if self.requested && self.done.load(Ordering::SeqCst) > self.idx {
            self.idx += 1;
            self.frames = 0;
        }
        ctx.request_repaint();
    }

    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        self.view.clear_color(visuals)
    }
}

fn save_png(path: &Path, img: &egui::ColorImage) -> Result<(), String> {
    let rgba: Vec<u8> = img
        .pixels
        .iter()
        .flat_map(|c| c.to_srgba_unmultiplied())
        .collect();
    image::save_buffer(
        path,
        &rgba,
        img.size[0] as u32,
        img.size[1] as u32,
        image::ColorType::Rgba8,
    )
    .map_err(|e| e.to_string())
}

/// App icon as PNG in the original and in a large size.
fn save_icons(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let sizes = [
        (windowkeeper::icon::SIZE, "icon.png"),
        (128, "icon-128.png"),
    ];
    sizes
        .into_iter()
        .map(|(n, file)| {
            let path = dir.join(file);
            let px = windowkeeper::icon::render(n);
            image::save_buffer(&path, &px, n, n, image::ColorType::Rgba8)
                .map_err(|e| e.to_string())?;
            Ok(path)
        })
        .collect()
}

fn main() {
    let out_dir = PathBuf::from(
        std::env::args()
            .nth(1)
            .unwrap_or_else(|| "docs/screenshots".into()),
    );
    if let Err(e) = std::fs::create_dir_all(&out_dir) {
        eprintln!("Ausgabeordner {} nicht anlegbar: {e}", out_dir.display());
        std::process::exit(1);
    }
    let steps: Vec<Step> = THEMES
        .iter()
        .flat_map(|&(theme, tname)| {
            let out_dir = &out_dir;
            PAGES.iter().map(move |&(page, pname)| Step {
                theme,
                page,
                file: out_dir.join(format!("{pname}-{tname}.png")),
            })
        })
        .collect();
    let expected: Vec<PathBuf> = steps.iter().map(|s| s.file.clone()).collect();
    // Remove stale files so success really means "freshly rendered".
    for f in &expected {
        let _ = std::fs::remove_file(f);
    }

    let done = Arc::new(AtomicUsize::new(0));
    let errors = Arc::new(Mutex::new(Vec::new()));
    let bridge = demo_bridge();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("WindowKeeper")
            .with_inner_size(WINDOW_SIZE)
            .with_resizable(false)
            .with_position([0.0, 0.0]),
        ..Default::default()
    };
    let (d, e) = (done.clone(), errors.clone());
    let result = eframe::run_native(
        "WindowKeeper",
        options,
        Box::new(move |cc| {
            Ok(Box::new(Driver {
                view: DemoView::new(cc, bridge),
                steps,
                idx: 0,
                frames: 0,
                since: Instant::now(),
                requested: false,
                done: d,
                errors: e,
            }))
        }),
    );
    if let Err(e) = result {
        eprintln!(
            "Fenster/OpenGL konnte nicht gestartet werden: {e}\n\
             Läuft ein X-Server (Xvfb) mit GLX, und ist LIBGL_ALWAYS_SOFTWARE=1 gesetzt? \
             Siehe scripts/export_screenshots.sh."
        );
        std::process::exit(1);
    }

    let mut ok = true;
    for err in errors.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        eprintln!("Fehler beim Speichern: {err}");
        ok = false;
    }
    match save_icons(&out_dir) {
        Ok(files) => println!(
            "{}",
            files
                .iter()
                .map(|f| f.display().to_string())
                .collect::<Vec<_>>()
                .join("\n")
        ),
        Err(e) => {
            eprintln!("Symbol konnte nicht gespeichert werden: {e}");
            ok = false;
        }
    }
    for f in &expected {
        match std::fs::metadata(f) {
            Ok(m) if m.len() > 0 => println!("{}", f.display()),
            _ => {
                eprintln!("Fehlt oder leer: {}", f.display());
                ok = false;
            }
        }
    }
    std::process::exit(if ok { 0 } else { 1 });
}
