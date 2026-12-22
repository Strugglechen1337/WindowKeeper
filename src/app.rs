//! Tray application: hidden message window, WinEvent hooks, timers, menu.

use crate::config::Config;
use crate::geometry::{resolve, MonitorDesc, Placement, ShowState};
use crate::layout::{Assigned, Change, Entry, EntryRef, Fit, Hidden};
use crate::layouts::{free_name, Layouts, MAX_LAYOUTS};
use crate::matching::{Claim, Identity};
use crate::monitors::{self, Screens, Seen, Standby, Step, Suitable};
use crate::state::RunState;
use crate::tray_event::{decode, TrayAction};
use crate::ui_model::{entries_text, exe_file_name, Bridge, UiCommand, UpdateStatus};
use crate::winapi::{self, hwnd_from, Applied};
use crate::{autostart, gui, icon, launcher, logger, updater, APP_NAME, APP_VERSION};
use crate::{log_error, log_info, log_warn};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HINSTANCE, HMODULE, HWND, LPARAM, LRESULT,
    POINT, WPARAM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_INFO, NIM_ADD,
    NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NOTIFYICONDATAW, NOTIFYICON_VERSION_4,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const WM_APP_TRAY: u32 = WM_APP + 1;
const WM_APP_WINEVENT: u32 = WM_APP + 2;
const WM_APP_QUIT: u32 = WM_APP + 3;
const WM_APP_UI: u32 = WM_APP + 4;
const WM_APP_COMMAND: u32 = WM_APP + 5;
const WM_APP_UPDATE_RESULT: u32 = WM_APP + 6;
const WM_APP_DISPLAY: u32 = WM_APP + 7;
const WM_APP_SCREENS: u32 = WM_APP + 8;

const TIMER_APPLY: usize = 2;
const TIMER_UPDATE: usize = 4;
const TIMER_WATCH_END: usize = 5;
const TIMER_TRAY: usize = 6;
const TIMER_VERIFY: usize = 7;
const TIMER_SCAN: usize = 8;
const TIMER_DISPLAY: usize = 9;
const TIMER_SEEN: usize = 10;

/// Re-check delays (ms) after a restore: apps like Teams, Outlook or Edge
/// often move their window again after it appeared.
const VERIFY_DELAYS_MS: [u64; 7] = [1500, 3000, 6000, 12000, 20000, 35000, 60000];
/// Only the first checks move a window back. The later ones merely notice that
/// a slowly loading window belongs to a different saved entry.
const REAPPLY_CHECKS: usize = 5;
/// After standby the windows are open already and settle quickly.
const STANDBY_CHECKS: usize = 3;
/// Pauses (seconds) between the attempts to find an entry for a new window: its
/// title is often only final once the app has loaded.
const MATCH_RETRY_SECS: [u64; 7] = [1, 1, 2, 4, 8, 15, 30];
/// How often a window that is not usable yet (hidden, untitled) is looked at
/// again. After that the periodic scan finds it once it is.
const APPEAR_RETRIES: usize = 3;
/// How often (once a second) to wait for an app that does not react.
const BUSY_RETRIES: usize = 60;
/// Interval of the fallback scan and how much Windows may delay it to save power.
const SCAN_MS: u32 = 3_000;
const SCAN_TOLERANCE_MS: u32 = 1_000;
/// Docking comes as a burst of display changes, and Windows moves windows around
/// itself for a moment: wait until it has been quiet for this long.
const DISPLAY_SETTLE_MS: u32 = 2_500;
/// How often to note where the windows are, and how much Windows may delay it.
const SEEN_MS: u32 = 5_000;
const SEEN_TOLERANCE_MS: u32 = 2_000;
/// A new version that ends within this time is taken back.
const UPDATE_WATCH: Duration = Duration::from_secs(3);
/// A failed automatic update check (e.g. no Wi-Fi yet after login) is repeated.
const UPDATE_RETRY_MS: u32 = 10 * 60_000;
const UPDATE_RETRIES: u32 = 6;
/// A restart for an update this soon after login still counts as login.
const LOGIN_PHASE: Duration = Duration::from_secs(5 * 60);

const ID_OPEN: usize = 1000;
const ID_SAVE: usize = 1001;
const ID_RESTORE: usize = 1002;
const ID_AUTOSTART: usize = 1004;
const ID_UPDATE: usize = 1005;
const ID_QUIT: usize = 1006;
/// First of the menu entries that switch to a layout.
const ID_LAYOUTS: usize = 2000;

const EVENT_SYSTEM_MOVESIZEEND: u32 = 0x000B;
const EVENT_SYSTEM_MINIMIZEEND: u32 = 0x0017;
const EVENT_OBJECT_DESTROY: u32 = 0x8001;
const EVENT_OBJECT_SHOW: u32 = 0x8002;
const EVENT_OBJECT_HIDE: u32 = 0x8003;
const EVENT_OBJECT_UNCLOAKED: u32 = 0x8018;

static MAIN_HWND: AtomicIsize = AtomicIsize::new(0);
static UPDATE_RUNNING: AtomicBool = AtomicBool::new(false);
/// True once the shell accepted NOTIFYICON_VERSION_4 for the tray icon.
static TRAY_V4: AtomicBool = AtomicBool::new(false);
/// True while the tray context menu runs its nested loop (ignore re-entrant clicks).
static MENU_OPEN: AtomicBool = AtomicBool::new(false);
static BRIDGE: OnceLock<Arc<Bridge>> = OnceLock::new();

/// The channel to the GUI thread (created once in [`run`]).
fn bridge() -> &'static Arc<Bridge> {
    BRIDGE.get_or_init(|| {
        Bridge::new(|| {
            let main = MAIN_HWND.load(Ordering::SeqCst);
            if main != 0 {
                unsafe {
                    let _ = PostMessageW(hwnd_from(main), WM_APP_UI, WPARAM(0), LPARAM(0));
                }
            }
        })
    })
}

/// Who started an update check (decides which result dialogs are shown).
#[derive(Clone, Copy, PartialEq, Eq)]
enum UpdateSource {
    Auto,
    Tray,
    Gui,
}

/// Why a window is moved.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reason {
    /// It is new or the user wants it: exactly as saved.
    Restore,
    /// Other monitors: as saved, but a minimized window stays minimized, an open
    /// one stays open and full screen stays full screen.
    Docking,
    /// The same monitors as before standby: not as saved, but to where it was.
    Standby,
}

/// A restored window that is still being re-checked.
struct Verify {
    due: Instant,
    done: usize,
    /// Consecutive checks the app did not react.
    busy: usize,
    placement: Placement,
    /// The window was seen at its target at least once.
    confirmed: bool,
    /// It left its target after that and was moved back.
    moved_back: bool,
    reason: Reason,
}

/// A new window waiting for its entry (or for its app to react).
struct Pending {
    due: Instant,
    tries: usize,
    busy: usize,
}

impl Pending {
    fn at(due: Instant) -> Pending {
        Pending {
            due,
            tries: 0,
            busy: 0,
        }
    }
}

struct App {
    hwnd: HWND,
    exe: PathBuf,
    cfg: Config,
    cfg_path: PathBuf,
    layouts: Layouts,
    layout_path: PathBuf,
    state: RunState,
    state_path: PathBuf,
    last_saved: String,
    watch_until: Option<Instant>,
    handled: HashSet<isize>,
    pending: HashMap<isize, Pending>,
    /// Restored windows to re-check.
    verify: HashMap<isize, Verify>,
    hicon: HICON,
    hooks: Vec<HWINEVENTHOOK>,
    taskbar_created: u32,
    update_retries: u32,
    /// Worst fit of the active layout to the monitors since it was applied. If
    /// it fits better again, the windows have to be put back.
    fit: Fit,
    /// Windows that could not be put back (completely) because they were
    /// minimized, hidden, on another desktop or not responding. They follow as
    /// soon as they show up: to this place, else to the saved one.
    later: HashMap<isize, Option<Placement>>,
    /// Layout used last with these monitors.
    chosen: HashMap<Vec<String>, String>,
    /// Where the windows are, to put them back after standby.
    seen: Seen,
    /// Other monitors (or resolutions) are in use now, but those of `seen` may
    /// come back.
    seen_kept: bool,
    standby: Standby,
    /// The monitors changed and that has not been dealt with yet.
    unsettled: bool,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| {
        let mut b = a.try_borrow_mut().ok()?;
        b.as_mut().map(f)
    })
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn copy_wide<const N: usize>(dst: &mut [u16; N], s: &str) {
    for (i, c) in s.encode_utf16().take(N - 1).enumerate() {
        dst[i] = c;
    }
}

fn message_box(text: &str, caption: &str, flags: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    let t = wide(text);
    let c = wide(caption);
    unsafe {
        MessageBoxW(
            None,
            PCWSTR(t.as_ptr()),
            PCWSTR(c.as_ptr()),
            flags | MB_SETFOREGROUND | MB_TOPMOST,
        )
    }
}

/// Resets the flag when it goes out of scope, also after a panic.
struct Running(&'static AtomicBool);

impl Running {
    /// `None` if it is set already.
    fn start(flag: &'static AtomicBool) -> Option<Running> {
        (!flag.swap(true, Ordering::SeqCst)).then_some(Running(flag))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

// ---------------------------------------------------------------- entry ----

/// Read a data file. If that is not possible, ask the user instead of starting
/// without it: the next save would replace the file.
fn load_or_ask<T>(
    path: &std::path::Path,
    load: fn(&std::path::Path) -> std::io::Result<(T, bool)>,
) -> Option<T> {
    loop {
        match load(path) {
            Ok((value, broken)) => {
                if broken {
                    log_warn!("{} war ungültig, als .bad gesichert", path.display());
                }
                return Some(value);
            }
            Err(e) => {
                log_error!("{} kann nicht gelesen werden: {e}", path.display());
                let text = format!(
                    "WindowKeeper kann diese Datei nicht lesen:\n{}\n\n{e}\n\n\
                     Vielleicht benutzt sie gerade ein anderes Programm. „Abbrechen“ beendet \
                     WindowKeeper, ohne etwas zu ändern.",
                    path.display()
                );
                if message_box(&text, APP_NAME, MB_RETRYCANCEL | MB_ICONWARNING) != IDRETRY {
                    return None;
                }
            }
        }
    }
}

pub fn run() {
    winapi::set_dpi_awareness();
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("WindowKeeper.exe"));
    let (data_dir, fell_back) = crate::paths::ensure_data_dir(&exe);
    logger::init(&data_dir.join("windowkeeper.log"));
    std::panic::set_hook(Box::new(|info| log_error!("panic: {info}")));
    log_info!("{APP_NAME} {APP_VERSION} gestartet ({})", exe.display());
    if fell_back {
        log_warn!(
            "Programmordner nicht beschreibbar, nutze {}",
            data_dir.display()
        );
    }

    let restarted = std::env::args().any(|a| a == "--restarted");
    let Some(_mutex) = acquire_single_instance(restarted) else {
        message_box(
            "WindowKeeper läuft bereits (Symbol im Infobereich der Taskleiste).",
            APP_NAME,
            MB_OK | MB_ICONINFORMATION,
        );
        return;
    };

    // Remove the previous EXE left over from an update (it may still be locked).
    let exe_for_cleanup = exe.clone();
    std::thread::spawn(move || {
        for _ in 0..30 {
            if updater::cleanup_old(&exe_for_cleanup) {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    });

    let cfg_path = data_dir.join("config.toml");
    let layout_path = data_dir.join("layout.json");
    let state_path = data_dir.join("state.json");
    let Some(cfg) = load_or_ask(&cfg_path, Config::load) else {
        return;
    };
    let Some(layouts) = load_or_ask(&layout_path, Layouts::load) else {
        return;
    };
    if !cfg_path.exists() {
        let _ = cfg.save(&cfg_path);
    }
    let state = RunState::load(&state_path);
    if autostart::refresh_path(&exe) {
        log_info!("Autostart-Pfad aktualisiert");
    }

    unsafe {
        let Ok(hmod) = GetModuleHandleW(None) else {
            return;
        };
        let class = w!("WindowKeeperHiddenWindow");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hmod.into(),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class,
            w!("WindowKeeper"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            hmod,
            None,
        ) else {
            log_error!("Fenster konnte nicht erstellt werden");
            return;
        };
        MAIN_HWND.store(hwnd.0 as isize, Ordering::SeqCst);

        let _ = bridge();
        let hicon = create_icon();
        let first_run = !cfg.first_run_done;
        let update_due = cfg.check_updates_on_start
            && updater::check_due(cfg.last_update_check, logger::now_secs());
        let app = App {
            hwnd,
            exe,
            cfg,
            cfg_path,
            layouts,
            layout_path,
            state,
            state_path,
            last_saved: String::new(),
            watch_until: None,
            handled: HashSet::new(),
            pending: HashMap::new(),
            verify: HashMap::new(),
            hicon,
            hooks: Vec::new(),
            taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
            update_retries: 0,
            fit: Fit::No,
            later: HashMap::new(),
            chosen: HashMap::new(),
            seen: Seen::default(),
            seen_kept: false,
            standby: Standby::default(),
            unsettled: false,
        };
        APP.with(|a| *a.borrow_mut() = Some(app));

        with_app(|app| {
            app.last_saved = app.layouts.to_json();
            tray_add(app);
            install_hooks(app);
            if !winapi::watch_screens(app.hwnd) {
                log_warn!("Windows meldet nicht, wenn die Bildschirme ausgehen");
            }
            SetTimer(app.hwnd, TIMER_TRAY, 30_000, None);
            // Startup: restore, start watching for late/new windows, and
            // optionally launch saved apps that are not running yet.
            // After an update in the middle of the day everything stays as it is.
            let starting = !restarted || winapi::shell_age().is_none_or(|a| a < LOGIN_PHASE);
            let mons = winapi::monitors();
            app.seen = Seen::on(mons.clone());
            if starting {
                if let Some(best) = better_layout(app, &mons) {
                    app.layouts.switch(best);
                    write_layout(app);
                    log_info!(
                        "Layout „{}“ passt zu den Monitoren",
                        app.layouts.active.label()
                    );
                }
                let n = restore(app, Reason::Restore);
                log_info!("Start-Wiederherstellung: {n} Fenster");
            } else {
                adopt(app);
                app.fit = app.layouts.active.fit(&mons);
                log_info!("Neustart nach Update: Fenster bleiben an ihrem Platz");
            }
            remember_if_fitting(app, &mons);
            refresh_watch_timers(app);
            if app.cfg.launch_on_start && starting && !app.layouts.active.is_empty() {
                let running: Vec<String> = winapi::enumerate(&mons)
                    .into_iter()
                    .map(|l| l.entry.identity.exe_path)
                    .collect();
                let to_launch = launcher::plan_launches(&app.layouts.active, &running);
                if !to_launch.is_empty() {
                    log_info!(
                        "Starte {} gespeicherte App(s) zeitversetzt",
                        to_launch.len()
                    );
                    launcher::launch_staggered(to_launch);
                }
            }
            if first_run {
                balloon(
                    app,
                    "WindowKeeper läuft im Infobereich der Taskleiste. \
                     Linksklick auf das Symbol öffnet die Übersicht, Rechtsklick das Menü.",
                );
                app.cfg.first_run_done = true;
                save_config(app);
            }
            if update_due {
                SetTimer(app.hwnd, TIMER_UPDATE, 15_000, None);
            }
        });

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    log_info!("{APP_NAME} beendet");
}

/// Create the single-instance mutex. After an update restart the previous
/// process may still be shutting down, so retry for a while.
fn acquire_single_instance(restarted: bool) -> Option<windows::Win32::Foundation::HANDLE> {
    let attempts = if restarted { 60 } else { 1 };
    for i in 0..attempts {
        unsafe {
            if let Ok(h) = CreateMutexW(None, true, w!("Local\\WindowKeeper_SingleInstance")) {
                if GetLastError() != ERROR_ALREADY_EXISTS {
                    return Some(h);
                }
                let _ = CloseHandle(h);
            }
        }
        if i + 1 < attempts {
            std::thread::sleep(Duration::from_millis(250));
        }
    }
    None
}

// ------------------------------------------------------------------ tray ----

fn create_icon() -> HICON {
    let rgba = icon::rgba();
    let mut bgra = rgba.clone();
    for px in bgra.chunks_mut(4) {
        px.swap(0, 2);
    }
    let and_mask = vec![0u8; (icon::SIZE * icon::SIZE / 8) as usize];
    unsafe {
        let hmod: HINSTANCE = GetModuleHandleW(None).map(|m| m.into()).unwrap_or_default();
        CreateIcon(
            hmod,
            icon::SIZE as i32,
            icon::SIZE as i32,
            1,
            32,
            and_mask.as_ptr(),
            bgra.as_ptr(),
        )
        .unwrap_or_default()
    }
}

fn nid(app: &App) -> NOTIFYICONDATAW {
    let mut n = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: app.hwnd,
        uID: 1,
        ..Default::default()
    };
    n.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
    n.uCallbackMessage = WM_APP_TRAY;
    n.hIcon = app.hicon;
    copy_wide(&mut n.szTip, "WindowKeeper – Fensterlayout merken");
    n
}

fn tray_add(app: &App) {
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &nid(app));
        // Opt in to the modern callback protocol (WM_CONTEXTMENU / NIN_SELECT);
        // must be repeated after every NIM_ADD (e.g. after an Explorer restart).
        let mut n = nid(app);
        n.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        let ok = Shell_NotifyIconW(NIM_SETVERSION, &n).as_bool();
        TRAY_V4.store(ok, Ordering::SeqCst);
    }
}

/// Make sure the icon still exists in the shell; re-add it if the shell lost it
/// (Explorer hiccup, missed `TaskbarCreated`, sleep/resume, remote session).
fn tray_check(app: &App) {
    let alive = unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid(app)).as_bool() };
    if !alive {
        log_warn!("Tray-Symbol fehlt in der Shell – wird neu angelegt");
        tray_add(app);
    }
}

fn balloon(app: &App, text: &str) {
    let mut n = nid(app);
    n.uFlags |= NIF_INFO;
    n.dwInfoFlags = NIIF_INFO;
    copy_wide(&mut n.szInfoTitle, APP_NAME);
    copy_wide(&mut n.szInfo, text);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &n);
    }
}

/// In `NOTIFYICON_VERSION_4` the icon position (screen coordinates) is packed
/// into `wParam` as signed 16-bit values. `None` if it looks unset.
fn tray_anchor(wparam: usize) -> Option<POINT> {
    let x = (wparam & 0xFFFF) as u16 as i16 as i32;
    let y = ((wparam >> 16) & 0xFFFF) as u16 as i16 as i32;
    (x != 0 || y != 0).then_some(POINT { x, y })
}

fn show_menu(hwnd: HWND, anchor: Option<POINT>) {
    // A menu is already open (nested loop): a second one would never appear.
    if let Some(_open) = Running::start(&MENU_OPEN) {
        show_menu_inner(hwnd, anchor);
    }
}

/// The active layout belongs to other monitors: ask before replacing it.
/// Returns whether to create a new one instead, `None` to do nothing.
fn ask_for_new_layout() -> Option<bool> {
    let (name, foreign) = with_app(|app| {
        let foreign = is_foreign(app, &winapi::monitors());
        (app.layouts.active.label().to_string(), foreign)
    })?;
    if !foreign {
        return Some(false);
    }
    let text = format!(
        "Das Layout „{name}“ gehört zu anderen Monitoren. Möchten Sie für die jetzigen ein \
         eigenes anlegen?\n\nJa: „{name}“ bleibt, wie es ist.\nNein: „{name}“ wird überschrieben."
    );
    match message_box(&text, APP_NAME, MB_YESNOCANCEL | MB_ICONQUESTION) {
        IDYES => Some(true),
        IDNO => Some(false),
        _ => None,
    }
}

/// Saving would replace a layout of other monitors, and there is room for more.
fn is_foreign(app: &App, mons: &[MonitorDesc]) -> bool {
    !app.layouts.active.is_for(mons) && app.layouts.count() < MAX_LAYOUTS
}

fn show_menu_inner(hwnd: HWND, anchor: Option<POINT>) {
    // Never fail silently: if the state is busy, still show the menu.
    let auto_start = autostart::is_enabled();
    let (layouts, active) =
        with_app(|app| (app.layouts.names(), app.layouts.position)).unwrap_or_default();
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            log_error!("Tray-Menü: CreatePopupMenu fehlgeschlagen");
            return;
        };
        let check = |on: bool| if on { MF_CHECKED } else { MF_UNCHECKED };
        let add = |id: usize, flags: MENU_ITEM_FLAGS, text: &str| {
            let t = wide(text);
            let _ = AppendMenuW(menu, MF_STRING | flags, id, PCWSTR(t.as_ptr()));
        };
        add(ID_OPEN, MENU_ITEM_FLAGS(0), "Übersicht öffnen");
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        add(ID_SAVE, MENU_ITEM_FLAGS(0), "Layout jetzt speichern");
        add(
            ID_RESTORE,
            MENU_ITEM_FLAGS(0),
            "Layout jetzt wiederherstellen",
        );
        if layouts.len() > 1 {
            if let Ok(sub) = CreatePopupMenu() {
                for (i, name) in layouts.iter().enumerate() {
                    let t = wide(&name.replace('&', "&&"));
                    let flags = MF_STRING | check(i == active);
                    let _ = AppendMenuW(sub, flags, ID_LAYOUTS + i, PCWSTR(t.as_ptr()));
                }
                // The submenu is destroyed together with the menu.
                let _ = AppendMenuW(menu, MF_POPUP, sub.0 as usize, w!("Layout wechseln"));
            }
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        add(
            ID_AUTOSTART,
            check(auto_start),
            "Mit Windows starten an/aus",
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        add(ID_UPDATE, MENU_ITEM_FLAGS(0), "Nach Updates suchen");
        add(ID_QUIT, MENU_ITEM_FLAGS(0), "Beenden");

        let _ = SetMenuDefaultItem(menu, ID_OPEN as u32, 0);
        let pt = anchor.unwrap_or_else(|| {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            pt
        });
        if !SetForegroundWindow(hwnd).as_bool() {
            log_warn!("Tray-Menü: SetForegroundWindow abgelehnt");
        }
        // The app state must not be borrowed here: the menu runs a nested loop.
        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
            pt.x,
            pt.y,
            0,
            hwnd,
            None,
        );
        let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        if cmd.0 > 0 {
            log_info!("Tray-Menü: Befehl {}", cmd.0);
            on_command(hwnd, cmd.0 as usize, 0);
        }
    }
}

/// Run a tray menu command. If the app state is momentarily borrowed (nested
/// message loop), retry via the message queue instead of silently dropping it.
fn on_command(hwnd: HWND, id: usize, tries: usize) {
    if id != ID_OPEN && id != ID_UPDATE && id != ID_QUIT && with_app(|_| ()).is_none() {
        if tries < 20 {
            log_warn!(
                "Tray-Befehl {id}: Zustand belegt, neuer Versuch {}",
                tries + 1
            );
            unsafe {
                let _ = PostMessageW(hwnd, WM_APP_COMMAND, WPARAM(id), LPARAM(tries as isize + 1));
            }
        } else {
            log_error!("Tray-Befehl {id} verworfen: Zustand dauerhaft belegt");
        }
        return;
    }
    match id {
        ID_OPEN => open_gui(),
        ID_SAVE => {
            // Nothing may be borrowed while the question is on the screen.
            if let Some(new) = ask_for_new_layout() {
                with_app(|app| {
                    let name = free_name(&app.layouts.names(), winapi::monitors().len());
                    let text = match new.then(|| save_as_new(app, &name)).flatten() {
                        Some(n) => format!("Neues Layout „{name}“ gespeichert ({n} Fenster)."),
                        None => format!("Layout gespeichert ({} Fenster).", snapshot(app)),
                    };
                    balloon(app, &text);
                });
            }
        }
        ID_RESTORE => {
            with_app(|app| {
                if app.layouts.active.is_empty() {
                    balloon(app, "Es ist noch kein Layout gespeichert.");
                    return;
                }
                let n = restore_manually(app);
                balloon(app, &format!("{n} Fenster wiederhergestellt."));
            });
        }
        ID_AUTOSTART => {
            with_app(|app| {
                let want = !autostart::is_enabled();
                if set_autostart(app, want) {
                    balloon(
                        app,
                        if want {
                            "Start mit Windows ist jetzt an."
                        } else {
                            "Start mit Windows ist jetzt aus."
                        },
                    );
                } else {
                    balloon(app, "Autostart konnte nicht geändert werden.");
                }
            });
        }
        ID_UPDATE => start_update_check(UpdateSource::Tray),
        ID_QUIT => unsafe {
            let _ = DestroyWindow(hwnd);
        },
        id if id >= ID_LAYOUTS => {
            with_app(|app| {
                let n = switch_layout(app, id - ID_LAYOUTS, false);
                balloon(app, &switched_text(app, n));
            });
        }
        _ => {}
    }
    with_app(|app| publish(app, false));
}

fn switched_text(app: &App, windows: usize) -> String {
    let name = app.layouts.active.label();
    format!("Layout „{name}“ ist aktiv, {windows} Fenster angeordnet.")
}

fn set_autostart(app: &App, want: bool) -> bool {
    match autostart::set(want, &app.exe) {
        Ok(()) => {
            log_info!("Autostart: {want}");
            true
        }
        Err(e) => {
            log_error!("Autostart fehlgeschlagen: {e}");
            false
        }
    }
}

// ------------------------------------------------------------------- gui ----

/// Open the overview window or bring the open one to the front.
fn open_gui() {
    with_app(|app| publish(app, true));
    gui::open_or_focus(bridge().clone());
}

/// Copy the current state into the snapshot the GUI renders. Skipped while
/// no GUI window exists (unless `force`).
fn publish(app: &App, force: bool) {
    let b = bridge();
    if !force && !b.is_ui_open() {
        return;
    }
    let watching = is_watching(app, Instant::now());
    let autostart = autostart::is_enabled();
    let monitors = winapi::monitors();
    let active = &app.layouts.active;
    b.update(|s| {
        s.settings = app.cfg.settings();
        s.autostart = autostart;
        s.last_save_at = match active.saved_at {
            0 => app.state.last_save_at,
            t => t,
        };
        s.last_restore_at = app.state.last_restore_at;
        s.last_update_check = app.cfg.last_update_check;
        s.watching = watching;
        s.layouts = app.layouts.names();
        s.active = app.layouts.position;
        s.entries = active.windows.clone();
        s.other_monitors = !active.is_empty() && active.fit(&monitors) == Fit::No;
        s.foreign = is_foreign(app, &monitors);
        s.undo = active.undo.as_ref().map(|u| (u.change, u.redo));
        s.monitors = monitors;
    });
}

fn handle_ui_command(cmd: UiCommand) {
    let b = bridge();
    match cmd {
        UiCommand::CheckUpdates => {
            start_update_check(UpdateSource::Gui);
            return;
        }
        UiCommand::SaveLayout => {
            with_app(|app| {
                let n = snapshot(app);
                b.notify(format!("Layout gespeichert ({n} Fenster)."));
            });
        }
        UiCommand::RestoreAll => {
            with_app(|app| {
                let n = restore_manually(app);
                b.notify(format!("{n} Fenster wiederhergestellt."));
            });
        }
        UiCommand::RestoreEntry(id) => {
            with_app(|app| restore_entry(app, &id));
        }
        UiCommand::SetIgnored(id, ignored) => {
            with_app(|app| {
                if let Some(i) = app.layouts.active.find(&id) {
                    app.layouts.active.windows[i].ignored = ignored;
                    write_layout(app);
                }
            });
        }
        UiCommand::SetLaunch(id, launch) => {
            with_app(|app| {
                if let Some(i) = app.layouts.active.find(&id) {
                    app.layouts.active.set_launch(i, launch);
                    write_layout(app);
                }
            });
        }
        UiCommand::DeleteEntry(id) => {
            with_app(|app| {
                if let Some(i) = app.layouts.active.find(&id) {
                    app.layouts.active.remove(&[i], Change::Delete);
                    write_layout(app);
                }
            });
        }
        UiCommand::FindUnused => {
            with_app(|app| {
                let live = winapi::enumerate(&winapi::monitors());
                let ids: Vec<isize> = live.iter().map(|l| l.hwnd).collect();
                let known: Vec<Identity> = live.into_iter().map(|l| l.entry.identity).collect();
                let unclear = winapi::unreadable_exes();
                let layout = &app.layouts.active;
                let unused = layout.unused(&ids, &known, winapi::exists, &unclear);
                b.update(|s| s.unused = Some(unused));
            });
        }
        UiCommand::CleanUp(entries) => {
            with_app(|app| {
                let layout = &mut app.layouts.active;
                let gone: Vec<usize> = entries.iter().filter_map(|r| layout.find(r)).collect();
                let before = layout.windows.len();
                layout.remove(&gone, Change::CleanUp);
                let n = before - layout.windows.len();
                write_layout(app);
                log_info!("Aufgeräumt: {n} Einträge entfernt");
                b.notify(format!("{} entfernt.", entries_text(n)));
            });
        }
        UiCommand::Undo => {
            with_app(|app| {
                if app.layouts.active.undo() {
                    // Do not move windows to places that are no longer saved.
                    app.verify.clear();
                    app.fit = app.layouts.active.fit(&winapi::monitors());
                    write_layout(app);
                    log_info!("Letzte Änderung rückgängig gemacht oder wiederholt");
                    b.notify("Der vorherige Stand ist zurück. Die Fenster bleiben, wo sie sind.");
                }
            });
        }
        UiCommand::SwitchLayout(name) => {
            with_app(|app| {
                if let Some(i) = app.layouts.index_of(&name) {
                    let n = switch_layout(app, i, false);
                    b.notify(switched_text(app, n));
                }
            });
        }
        UiCommand::AddLayout(name) => {
            with_app(|app| match save_as_new(app, &name) {
                Some(n) => b.notify(format!("Neues Layout gespeichert ({n} Fenster).")),
                None => b.notify("Das Layout konnte nicht angelegt werden."),
            });
        }
        UiCommand::RenameLayout(name) => {
            with_app(|app| {
                let old = app.layouts.active.label().to_string();
                if app.layouts.rename(&name) {
                    let new = app.layouts.active.label();
                    for n in app.chosen.values_mut().filter(|n| **n == old) {
                        *n = new.to_string();
                    }
                    write_layout(app);
                } else {
                    b.notify("Dieser Name ist nicht möglich.");
                }
            });
        }
        UiCommand::DeleteLayout => {
            with_app(|app| {
                let name = app.layouts.active.label().to_string();
                if app.layouts.delete_active() {
                    app.verify.clear();
                    app.fit = app.layouts.active.fit(&winapi::monitors());
                    write_layout(app);
                    refresh_watch_timers(app);
                    log_info!("Layout „{name}“ gelöscht");
                    b.notify(format!("Layout „{name}“ gelöscht."));
                }
            });
        }
        UiCommand::SetAutostart(want) => {
            with_app(|app| {
                if !set_autostart(app, want) {
                    b.notify("Autostart konnte nicht geändert werden.");
                }
            });
        }
        UiCommand::SetSettings(edit) => {
            with_app(|app| {
                if app.cfg.apply_settings(&edit) {
                    save_config(app);
                    refresh_watch_timers(app);
                    log_info!("Einstellungen über die Oberfläche geändert");
                }
            });
        }
    }
    with_app(|app| publish(app, false));
}

/// Restore a single saved entry (also if it is ignored). Never starts programs.
fn restore_entry(app: &mut App, id: &EntryRef) {
    let b = bridge();
    let Some(idx) = app.layouts.active.find(id) else {
        b.notify("Der Eintrag existiert nicht mehr.");
        return;
    };
    let name = exe_file_name(&id.identity.exe_path).to_string();
    let mons = winapi::monitors();
    let live = winapi::enumerate(&mons);
    let assigned = live.iter().position(|l| {
        app.layouts
            .active
            .claims
            .get(&l.hwnd)
            .is_some_and(|a| a.entry == idx)
    });
    let Some(li) = assigned.or_else(|| {
        let ids: Vec<_> = live.iter().map(|l| l.entry.identity.clone()).collect();
        app.layouts.active.live_index_for(idx, &ids)
    }) else {
        b.notify(format!(
            "„{name}“ ist nicht geöffnet – es wurde nichts gestartet."
        ));
        return;
    };
    let hwnd = live[li].hwnd;
    app.seen.windows.remove(&hwnd);
    if place(app, hwnd, idx, &mons, Reason::Restore) {
        mark_restored(app);
        b.notify(format!("Fenster von „{name}“ wiederhergestellt."));
    } else {
        b.notify(format!(
            "Das Fenster von „{name}“ konnte nicht verschoben werden."
        ));
    }
}

fn mark_saved(app: &mut App) {
    app.state.last_save_at = logger::now_secs();
    save_state(app);
}

fn mark_restored(app: &mut App) {
    app.state.last_restore_at = logger::now_secs();
    save_state(app);
}

fn save_state(app: &App) {
    if let Err(e) = app.state.save(&app.state_path) {
        log_error!("state.json konnte nicht gespeichert werden: {e}");
    }
}

fn save_config(app: &App) {
    if let Err(e) = app.cfg.save(&app.cfg_path) {
        log_error!("config.toml konnte nicht gespeichert werden: {e}");
    }
}

// ----------------------------------------------------------------- hooks ----

unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if id_object != 0 || id_child != 0 || hwnd.0.is_null() {
        return;
    }
    // Top-level windows only.
    if GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_CHILD.0 != 0 {
        return;
    }
    // Tooltips, menus and popups appear all the time and are never restored.
    if matches!(event, EVENT_OBJECT_SHOW | EVENT_OBJECT_UNCLOAKED) && !winapi::is_main_window(hwnd)
    {
        return;
    }
    let main = MAIN_HWND.load(Ordering::SeqCst);
    if main != 0 {
        let _ = PostMessageW(
            hwnd_from(main),
            WM_APP_WINEVENT,
            WPARAM(event as usize),
            LPARAM(hwnd.0 as isize),
        );
    }
}

fn install_hooks(app: &mut App) {
    for ev in [
        EVENT_SYSTEM_MOVESIZEEND,
        EVENT_SYSTEM_MINIMIZEEND,
        EVENT_OBJECT_DESTROY,
        EVENT_OBJECT_SHOW,
        EVENT_OBJECT_HIDE,
        EVENT_OBJECT_UNCLOAKED,
    ] {
        let h = unsafe {
            SetWinEventHook(
                ev,
                ev,
                HMODULE::default(),
                Some(win_event_proc),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        };
        if h.0.is_null() {
            log_warn!("WinEvent-Hook {ev:#x} fehlgeschlagen");
        } else {
            app.hooks.push(h);
        }
    }
}

fn on_win_event(app: &mut App, event: u32, id: isize) {
    let now = Instant::now();
    match event {
        EVENT_OBJECT_SHOW | EVENT_OBJECT_UNCLOAKED => {
            let new = is_watching(app, now) && !app.handled.contains(&id);
            if new || app.later.contains_key(&id) {
                queue(app, id, Pending::at(now + Duration::from_millis(600)));
            }
        }
        EVENT_SYSTEM_MINIMIZEEND => {
            if app.later.contains_key(&id) {
                queue(app, id, Pending::at(now + Duration::from_millis(150)));
            }
        }
        EVENT_SYSTEM_MOVESIZEEND => {
            // The user took over this window.
            app.handled.insert(id);
            app.later.remove(&id);
            app.pending.remove(&id);
            app.verify.remove(&id);
            if app.unsettled || app.seen_kept {
                // It stays there when the monitors of before return.
                app.seen.windows.remove(&id);
            }
            note_window(app, id);
        }
        EVENT_OBJECT_DESTROY | EVENT_OBJECT_HIDE => {
            if event == EVENT_OBJECT_DESTROY {
                app.handled.remove(&id);
                app.later.remove(&id);
                app.seen.windows.remove(&id);
                app.layouts.retain_windows(|w| w != id);
            }
            app.pending.remove(&id);
            app.verify.remove(&id);
        }
        _ => {}
    }
}

// ------------------------------------------------------------ save/restore ----

/// Write the layout if it changed. Returns true if the file was written.
fn write_layout(app: &mut App) -> bool {
    let json = app.layouts.to_json();
    if json == app.last_saved {
        return false;
    }
    match app.layouts.save(&app.layout_path) {
        Ok(()) => {
            app.last_saved = json;
            true
        }
        Err(e) => {
            log_error!("layout.json konnte nicht gespeichert werden: {e}");
            false
        }
    }
}

/// Capture the current windows into the saved layout (manual save only).
/// Returns the number of captured windows.
fn snapshot(app: &mut App) -> usize {
    let mons = winapi::monitors();
    if mons.is_empty() {
        return 0;
    }
    let live = winapi::enumerate(&mons);
    let hidden = hidden_windows(app, &live);
    let n = live.len();
    forget_standby(app);
    // The current positions are the wanted ones now: stop moving windows.
    app.verify.clear();
    app.pending.clear();
    let ids: Vec<isize> = live.iter().map(|l| l.hwnd).collect();
    let entries: Vec<Entry> = live.into_iter().map(|l| l.entry).collect();
    app.handled.extend(&ids);
    app.later.retain(|id, _| !ids.contains(id));
    let layout = &mut app.layouts.active;
    layout.capture(&ids, entries, &hidden, &mons, logger::now_secs());
    app.fit = layout.fit(&mons);
    remember_choice(app, &mons);
    write_layout(app);
    mark_saved(app);
    refresh_watch_timers(app);
    note_windows(app);
    publish(app, false);
    n
}

/// Save the current windows as a new layout. Returns their number.
fn save_as_new(app: &mut App, name: &str) -> Option<usize> {
    if !app.layouts.add(name) {
        return None;
    }
    let n = snapshot(app);
    // Before that it was only a copy, nothing to go back to.
    app.layouts.active.undo = None;
    write_layout(app);
    log_info!("Neues Layout „{}“", app.layouts.active.label());
    Some(n)
}

/// Windows that hold an entry but are not among the `shown` ones.
fn hidden_windows(app: &App, shown: &[winapi::Live]) -> Vec<Hidden> {
    let ids: Vec<isize> = shown.iter().map(|l| l.hwnd).collect();
    app.layouts.active.hidden(&ids, winapi::identity)
}

fn is_watching(app: &App, now: Instant) -> bool {
    if app.layouts.active.is_empty() {
        return false;
    }
    app.cfg.watch_always || app.watch_until.is_some_and(|t| now < t)
}

/// Start or stop the late-window watch and periodic fallback scan timers.
fn refresh_watch_timers(app: &mut App) {
    unsafe {
        let _ = KillTimer(app.hwnd, TIMER_WATCH_END);
        let _ = KillTimer(app.hwnd, TIMER_SCAN);
        if app.cfg.follow_monitors && !app.layouts.active.is_empty() {
            SetCoalescableTimer(app.hwnd, TIMER_SEEN, SEEN_MS, None, SEEN_TOLERANCE_MS);
        } else {
            let _ = KillTimer(app.hwnd, TIMER_SEEN);
        }
    }
    if app.layouts.active.is_empty() {
        app.watch_until = None;
        app.pending.clear();
        return;
    }
    if app.cfg.watch_always {
        app.watch_until = None;
        unsafe {
            SetCoalescableTimer(app.hwnd, TIMER_SCAN, SCAN_MS, None, SCAN_TOLERANCE_MS);
        }
    } else if app.cfg.restore_watch_minutes > 0 {
        let mins = app.cfg.restore_watch_minutes;
        app.watch_until = Some(Instant::now() + Duration::from_secs(mins as u64 * 60));
        unsafe {
            SetTimer(app.hwnd, TIMER_WATCH_END, mins * 60_000, None);
            SetCoalescableTimer(app.hwnd, TIMER_SCAN, SCAN_MS, None, SCAN_TOLERANCE_MS);
        }
    } else {
        app.watch_until = None;
        app.pending.clear();
    }
}

/// Put a window at the place of a saved entry, see [`put`].
fn place(app: &mut App, id: isize, entry: usize, mons: &[MonitorDesc], reason: Reason) -> bool {
    let certain = app
        .layouts
        .active
        .claims
        .get(&id)
        .is_some_and(|a| a.certain && a.entry == entry);
    app.layouts
        .active
        .claims
        .insert(id, Assigned { entry, certain });
    let placement = app.layouts.active.windows[entry].placement.clone();
    put(app, id, placement, mons, reason)
}

/// Move a window and keep an eye on it. Returns false if Windows refuses (e.g.
/// windows of elevated apps).
fn put(app: &mut App, id: isize, to: Placement, mons: &[MonitorDesc], reason: Reason) -> bool {
    app.handled.insert(id);
    let back = reason == Reason::Standby;
    let keep_state = reason != Reason::Restore;
    let mut placement = to.clone();
    if keep_state {
        let was_full_screen = back && mons.iter().any(|m| to.rect.covers(&m.rect));
        if winapi::is_full_screen(id, mons) && !was_full_screen {
            app.pending.remove(&id);
            return false;
        }
        placement = placement.keeping(winapi::is_minimized(id));
    }
    // Where it follows to if it cannot be put there completely now.
    let follow = back.then_some(to);
    match winapi::apply(id, &placement, mons, back) {
        Applied::Done => {
            app.pending.remove(&id);
            if keep_state && placement.state == ShowState::Minimized {
                // Some apps open at the place they had before, and the size may
                // be off on a monitor with another scaling: check again then.
                app.later.insert(id, follow);
            }
            note_window(app, id);
            schedule_verify(app, id, placement, reason);
            true
        }
        Applied::Busy => {
            let mut p = app
                .pending
                .remove(&id)
                .unwrap_or_else(|| Pending::at(Instant::now()));
            p.busy += 1;
            if p.busy <= BUSY_RETRIES {
                p.due = Instant::now() + Duration::from_secs(1);
                queue(app, id, p);
                if keep_state {
                    app.later.insert(id, follow);
                }
            }
            true
        }
        Applied::Failed => {
            app.pending.remove(&id);
            false
        }
    }
}

/// Look at a window again at `p.due`.
fn queue(app: &mut App, id: isize, p: Pending) {
    // Do not restart a running timer: many windows in a row (as after login)
    // would postpone it again and again.
    if app.pending.is_empty() {
        unsafe {
            SetTimer(app.hwnd, TIMER_APPLY, 400, None);
        }
    }
    app.pending.insert(id, p);
}

fn restore_manually(app: &mut App) -> usize {
    forget_standby(app);
    let n = restore(app, Reason::Restore);
    log_info!("Manuelle Wiederherstellung: {n} Fenster");
    n
}

/// Apply the saved layout to all matching windows. Returns how many were applied.
fn restore(app: &mut App, reason: Reason) -> usize {
    let mons = winapi::monitors();
    app.fit = app.layouts.active.fit(&mons);
    if mons.is_empty() || app.layouts.active.is_empty() {
        return 0;
    }
    let live = winapi::enumerate(&mons);
    let handles: Vec<isize> = live.iter().map(|l| l.hwnd).collect();
    let known = app.later.keys().chain(&app.handled).copied();
    app.later = known
        .filter(|id| !handles.contains(id) && winapi::exists(*id))
        .map(|id| (id, None))
        .collect();
    app.handled.retain(|id| handles.contains(id));
    let ids: Vec<_> = live.iter().map(|l| l.entry.identity.clone()).collect();
    let hidden = hidden_windows(app, &live);
    let layout = &app.layouts.active;
    let matches = layout.restore_plan_claimed(&ids, &layout.known_claims(&handles), &hidden);
    let mut n = 0;
    for (l, m) in live.iter().zip(&matches) {
        if let Some(si) = m {
            n += usize::from(place(app, l.hwnd, *si, &mons, reason));
        }
    }
    if n > 0 {
        mark_restored(app);
    }
    publish(app, false);
    n
}

/// Activate another layout and arrange the windows. Returns their number.
fn switch_layout(app: &mut App, i: usize, automatic: bool) -> usize {
    if app.layouts.switch(i) {
        app.verify.clear();
        write_layout(app);
        refresh_watch_timers(app);
    }
    if !automatic {
        remember_choice(app, &winapi::monitors());
        forget_standby(app);
    }
    let n = restore(
        app,
        if automatic {
            Reason::Docking
        } else {
            Reason::Restore
        },
    );
    log_info!(
        "Layout „{}“ aktiviert: {n} Fenster",
        app.layouts.active.label()
    );
    n
}

// -------------------------------------------------------------- monitors ----

/// The active layout is the one to use with these monitors.
fn remember_choice(app: &mut App, mons: &[MonitorDesc]) {
    if !mons.is_empty() {
        let name = app.layouts.active.label().to_string();
        app.chosen.insert(monitors::key(mons), name);
    }
}

/// [`remember_choice`] without the user having said so.
fn remember_if_fitting(app: &mut App, mons: &[MonitorDesc]) {
    if app.layouts.active.fit(mons) != Fit::No {
        remember_choice(app, mons);
    }
}

/// The layout to change to because of the monitors, if any: the one used with
/// them before, else the one that suits them best.
fn better_layout(app: &App, mons: &[MonitorDesc]) -> Option<usize> {
    if !app.cfg.follow_monitors {
        return None;
    }
    app.chosen
        .get(&monitors::key(mons))
        .and_then(|name| app.layouts.index_of(name))
        .or_else(|| app.layouts.best_for(mons))
        .filter(|&i| i != app.layouts.position)
}

/// A monitor was attached, removed or changed.
fn on_display_change(app: &mut App) {
    app.fit = app.fit.min(app.layouts.active.fit(&winapi::monitors()));
    app.unsettled = true;
    settle_in(app, DISPLAY_SETTLE_MS);
    publish(app, false);
}

fn settle_in(app: &App, ms: u32) {
    unsafe {
        SetTimer(app.hwnd, TIMER_DISPLAY, ms, None);
    }
}

/// The monitors have not changed for a moment: put the windows in order.
fn on_display_settled(app: &mut App) {
    unsafe {
        let _ = KillTimer(app.hwnd, TIMER_DISPLAY);
    }
    let mons = winapi::monitors();
    let screens = app.standby.screens(Instant::now());
    let suitable = match better_layout(app, &mons) {
        Some(_) => Suitable::Other,
        None if app.layouts.active.fit(&mons) != Fit::No => Suitable::Active,
        None => Suitable::None,
    };
    let step = monitors::next_step(&app.seen.monitors, &mons, screens, suitable);
    if let (Step::Wait(t), true) = (step, app.cfg.follow_monitors) {
        // Without a time, the next change or turning on the screens goes on here.
        if let Some(t) = t {
            settle_in(app, t.as_millis() as u32 + 100);
        }
        return;
    }
    app.unsettled = false;
    if !app.verify.is_empty() {
        start_verify_timer(app);
    }
    if !app.cfg.follow_monitors {
        see_anew(app, mons);
        return;
    }
    if step == Step::PutBack {
        put_back(app, &mons, screens);
    } else {
        arrange(app, &mons, screens);
    }
    remember_if_fitting(app, &mons);
    note_windows(app);
}

/// Other monitors than before: use the layout for them, if there is one.
fn arrange(app: &mut App, mons: &[MonitorDesc], screens: Screens) {
    let other_place = monitors::key(&app.seen.monitors) != monitors::key(mons);
    if screens.waking() {
        app.seen_kept = true;
    } else {
        see_anew(app, mons.to_vec());
    }
    let fit = app.layouts.active.fit(mons);
    if let Some(best) = better_layout(app, mons) {
        let n = switch_layout(app, best, true);
        balloon(app, &switched_text(app, n));
    } else if fit > app.fit || (other_place && fit >= Fit::SameModels) {
        let n = restore(app, Reason::Docking);
        log_info!("Monitore gewechselt: {n} Fenster wiederhergestellt");
    } else {
        if other_place {
            // Nothing is saved for this place: leave the windows to Windows.
            app.verify.clear();
        }
        log_info!("Monitore gewechselt: nichts zu tun");
    }
}

/// The monitors of before are back: so are the windows, wherever they were.
fn put_back(app: &mut App, mons: &[MonitorDesc], screens: Screens) {
    let other_layout = better_layout(app, mons);
    if let Some(i) = other_layout {
        // Changed meanwhile because of the monitors that were left.
        app.layouts.switch(i);
        app.verify.clear();
        write_layout(app);
        refresh_watch_timers(app);
    }
    app.fit = app.layouts.active.fit(mons);
    // As long as the resolution may still change, the original places count.
    app.seen_kept = screens.waking() && !monitors::same_arrangement(&app.seen.monitors, mons);
    if !app.seen_kept {
        app.seen.monitors = mons.to_vec();
    }
    let live = winapi::enumerate(mons);
    let handles: Vec<isize> = live.iter().map(|l| l.hwnd).collect();
    let ids: Vec<_> = live.iter().map(|l| l.entry.identity.clone()).collect();
    let hidden = hidden_windows(app, &live);
    let layout = &app.layouts.active;
    let ignored = layout.is_ignored(&ids, &layout.known_claims(&handles), &hidden);
    let places = app.seen.windows.clone();
    let unfinished = std::mem::take(&mut app.verify);
    let mut moved = 0;
    for (l, ignored) in live.iter().zip(ignored) {
        let id = l.hwnd;
        if app.pending.get(&id).is_some_and(|p| p.busy > 0) {
            // It is on its way to its place, only the app does not react yet.
            continue;
        }
        // Restored shortly before that: its app may still be loading and move it.
        let restored = unfinished
            .get(&id)
            .filter(|v| v.reason != Reason::Standby && v.done < REAPPLY_CHECKS);
        let (p, reason) = match (restored, places.get(&id)) {
            (Some(v), _) => (&v.placement, Reason::Docking),
            (None, Some(p)) if !ignored => (p, Reason::Standby),
            _ => continue,
        };
        let to = p.keeping(winapi::is_minimized(id));
        let there = winapi::is_applied(id, &to, mons, reason == Reason::Standby);
        let new = app.pending.remove(&id);
        moved += usize::from(put(app, id, p.clone(), mons, reason) && !there);
        if let Some(new) = new {
            // It may still turn out to belong to an entry.
            app.pending.entry(id).or_insert(new);
            app.handled.remove(&id);
        }
    }
    // Those that cannot be seen now follow when they show up.
    for (id, p) in places {
        if !handles.contains(&id) && winapi::exists(id) {
            app.handled.remove(&id);
            app.later.entry(id).or_insert(Some(p));
        }
    }
    log_info!("Monitore wie zuvor: {moved} Fenster zurück an ihrem Platz");
    if other_layout.is_some() {
        balloon(app, &switched_text(app, moved));
    }
    publish(app, false);
}

/// Other monitors are in use, and those of before are not expected back.
fn see_anew(app: &mut App, mons: Vec<MonitorDesc>) {
    app.later.retain(|&id, place| {
        let gone = place
            .as_ref()
            .is_some_and(|p| resolve(p, &mons).is_none_or(|r| !r.monitor_found));
        if gone {
            // It cannot return there: leave it to Windows like the open ones.
            app.handled.insert(id);
        }
        !gone
    });
    app.seen = Seen::on(mons);
    app.seen_kept = false;
}

/// The user arranges the windows now: how it was before a standby that is not
/// over yet no longer counts.
fn forget_standby(app: &mut App) {
    if app.unsettled || app.seen_kept {
        see_anew(app, winapi::monitors());
    }
    if app.unsettled {
        // There may be no further change to wait for.
        settle_in(app, DISPLAY_SETTLE_MS);
    }
}

/// The screens were turned off (or the computer goes to sleep) or on again.
fn on_screens(app: &mut App, on: bool) {
    if !on {
        // Before the monitors disconnect and Windows moves everything.
        note_windows(app);
    }
    if app.standby.set(on, Instant::now()) {
        log_info!("Bildschirme {}", if on { "wieder an" } else { "aus" });
        if on && app.unsettled {
            settle_in(app, DISPLAY_SETTLE_MS);
        }
    }
}

/// Note where the windows are, unless that is about to change or nobody is there.
fn note_windows(app: &mut App) {
    let screens = app.standby.screens(Instant::now());
    let active = app.cfg.follow_monitors && !app.layouts.active.is_empty();
    if !active || app.unsettled || screens == Screens::Off {
        return;
    }
    if app.seen_kept {
        if screens.waking() {
            return;
        }
        // They did not come back.
        see_anew(app, winapi::monitors());
    } else if !winapi::unchanged(&app.seen.monitors) {
        let mons = winapi::monitors();
        if !monitors::same_arrangement(&app.seen.monitors, &mons) {
            // Faster than the message from Windows.
            on_display_change(app);
            return;
        }
        app.seen.monitors = mons;
    }
    let places = winapi::placements(&app.seen.monitors);
    // Otherwise a monitor was removed meanwhile and Windows is moving them.
    if winapi::unchanged(&app.seen.monitors) {
        app.seen.update(places, winapi::exists);
    }
}

/// Note where this window is now.
fn note_window(app: &mut App, id: isize) {
    if !app.unsettled && !app.seen_kept {
        if let Some(p) = winapi::placement(id, &app.seen.monitors) {
            app.seen.windows.insert(id, p);
        }
    }
}

/// Take over the current windows without moving them.
fn adopt(app: &mut App) {
    let live = winapi::enumerate(&winapi::monitors());
    let ids: Vec<_> = live.iter().map(|l| l.entry.identity.clone()).collect();
    let matches = app.layouts.active.restore_plan(&ids);
    for (l, m) in live.iter().zip(matches) {
        app.handled.insert(l.hwnd);
        if let Some(entry) = m {
            let certain = false;
            app.layouts
                .active
                .claims
                .insert(l.hwnd, Assigned { entry, certain });
        }
    }
}

/// Re-check a restored window a few times and re-apply if the app moved it.
fn schedule_verify(app: &mut App, hwnd: isize, placement: Placement, reason: Reason) {
    if app.verify.is_empty() {
        start_verify_timer(app);
    }
    let due = Instant::now() + Duration::from_millis(VERIFY_DELAYS_MS[0]);
    app.verify.insert(
        hwnd,
        Verify {
            due,
            done: 0,
            busy: 0,
            // Opened by the user from now on: leave it open.
            confirmed: reason != Reason::Restore && placement.state == ShowState::Minimized,
            placement,
            moved_back: false,
            reason,
        },
    );
}

fn start_verify_timer(app: &App) {
    unsafe {
        SetTimer(app.hwnd, TIMER_VERIFY, 500, None);
    }
}

fn process_verify(app: &mut App) {
    if app.unsettled {
        // The places may not exist at the moment. This goes on once they do.
        unsafe {
            let _ = KillTimer(app.hwnd, TIMER_VERIFY);
        }
        return;
    }
    let now = Instant::now();
    let due: Vec<isize> = app
        .verify
        .iter()
        .filter(|(_, v)| v.due <= now)
        .map(|(k, _)| *k)
        .collect();
    if !due.is_empty() {
        let mons = winapi::monitors();
        let live = winapi::enumerate(&mons);
        let plan = plan_for(app, &live);
        for id in due {
            let Some(v) = app.verify.remove(&id) else {
                continue;
            };
            let entry = live
                .iter()
                .position(|l| l.hwnd == id && v.reason != Reason::Standby)
                .and_then(|i| plan[i]);
            if let Some(v) = verify_window(app, id, v, entry, &mons) {
                app.verify.insert(id, v);
            }
        }
    }
    if app.verify.is_empty() {
        unsafe {
            let _ = KillTimer(app.hwnd, TIMER_VERIFY);
        }
    }
}

/// One check of a restored window. Returns the state for the next check or
/// `None` if the window is left alone from now on.
fn verify_window(
    app: &mut App,
    id: isize,
    mut v: Verify,
    entry: Option<usize>,
    mons: &[MonitorDesc],
) -> Option<Verify> {
    // The title is often only final once the app has loaded (Outlook, Teams):
    // move over to the entry that really belongs to the window.
    let mut reassigned = false;
    if let Some(entry) =
        entry.filter(|&e| app.layouts.active.claims.get(&id).map(|a| a.entry) != Some(e))
    {
        let e = &app.layouts.active.windows[entry];
        log_info!("Fenster neu zugeordnet: {}", e.identity.title);
        v.placement = e.placement.clone();
        if v.reason != Reason::Restore {
            v.placement = v.placement.keeping(winapi::is_minimized(id));
        }
        v.confirmed = false;
        v.moved_back = false;
        reassigned = true;
        let certain = false;
        app.layouts
            .active
            .claims
            .insert(id, Assigned { entry, certain });
    }
    let want_min = v.placement.state == ShowState::Minimized;
    if v.confirmed && winapi::is_minimized(id) != want_min {
        // It was in place already, so the user minimized or opened it.
        return None;
    }
    let back = v.reason == Reason::Standby;
    if winapi::is_applied(id, &v.placement, mons, back) {
        v.confirmed = true;
    } else if reassigned || v.done < REAPPLY_CHECKS {
        if v.moved_back && winapi::is_foreground(id) {
            // Moved away again while in use: that is the user, not the app.
            return None;
        }
        let before = winapi::window_rect(id);
        match winapi::apply(id, &v.placement, mons, back) {
            Applied::Busy if v.busy < BUSY_RETRIES => {
                v.busy += 1;
                v.due = Instant::now() + Duration::from_secs(1);
                return Some(v);
            }
            Applied::Done if winapi::window_rect(id) == before => {
                // The app insists on its own size: this is as close as it gets.
                v.confirmed = true;
            }
            Applied::Done => {
                v.moved_back = v.confirmed;
                log_info!(
                    "Fenster nach dem Start erneut positioniert (Versuch {})",
                    v.done + 1
                );
            }
            Applied::Busy | Applied::Failed => {}
        }
    }
    v.busy = 0;
    v.done += 1;
    if back && v.done >= STANDBY_CHECKS {
        return None;
    }
    let delay = VERIFY_DELAYS_MS.get(v.done)? - VERIFY_DELAYS_MS[v.done - 1];
    v.due = Instant::now() + Duration::from_millis(delay);
    Some(v)
}

/// Match live windows to saved entries, keeping existing assignments.
fn plan_for(app: &App, live: &[winapi::Live]) -> Vec<Option<usize>> {
    let ids: Vec<Identity> = live.iter().map(|l| l.entry.identity.clone()).collect();
    let claims: Vec<Claim> = live
        .iter()
        .map(|l| {
            let new = !app.handled.contains(&l.hwnd);
            let checking = app
                .verify
                .get(&l.hwnd)
                .is_some_and(|v| v.reason != Reason::Standby);
            match app.layouts.active.claims.get(&l.hwnd) {
                Some(a) if !a.certain && (new || checking) => Claim::Soft(a.entry),
                None if new => Claim::Free,
                a => Claim::Settled(a.map(|a| a.entry)),
            }
        })
        .collect();
    let hidden = hidden_windows(app, live);
    app.layouts
        .active
        .restore_plan_claimed(&ids, &claims, &hidden)
}

/// Restore windows that appeared recently.
fn process_pending(app: &mut App) {
    let now = Instant::now();
    let due: Vec<isize> = app
        .pending
        .iter()
        .filter(|(_, p)| p.due <= now)
        .map(|(k, _)| *k)
        .collect();
    let (ready, waiting): (Vec<_>, Vec<_>) =
        due.into_iter().partition(|&id| winapi::is_tracked(id));
    for id in waiting {
        match app.pending.get_mut(&id) {
            // Already has its entry, but the app stopped reacting.
            Some(p) if p.busy > 0 && p.busy < BUSY_RETRIES && winapi::exists(id) => {
                p.busy += 1;
                p.due = now + Duration::from_secs(1);
            }
            // Still hidden, cloaked or untitled.
            _ => {
                retry_pending(app, id, &[1; APPEAR_RETRIES]);
            }
        }
    }
    if !ready.is_empty() {
        let mons = winapi::monitors();
        let live = winapi::enumerate(&mons);
        let matches = plan_for(app, &live);
        let mut restored_any = false;
        for id in ready {
            let found = live.iter().position(|l| l.hwnd == id);
            if let Some(Some(p)) = app.later.get(&id).filter(|_| found.is_some()).cloned() {
                app.later.remove(&id);
                put(app, id, p, &mons, Reason::Standby);
                continue;
            }
            match found.and_then(|i| matches[i]) {
                Some(si) => {
                    let first = app.pending.get(&id).is_none_or(|p| p.busy == 0);
                    let reason = match app.later.remove(&id) {
                        Some(_) => Reason::Docking,
                        None => Reason::Restore,
                    };
                    if place(app, id, si, &mons, reason) {
                        restored_any = true;
                        if first {
                            log_info!(
                                "Fenster wiederhergestellt: {}",
                                app.layouts.active.windows[si].identity.title
                            );
                        }
                    }
                }
                None => {
                    if !retry_pending(app, id, &MATCH_RETRY_SECS) {
                        // Not part of the layout. Without this it would jump away
                        // as soon as another window frees an entry.
                        app.handled.insert(id);
                        app.later.remove(&id);
                    }
                }
            }
        }
        if restored_any {
            mark_restored(app);
            publish(app, false);
        }
    }
    if app.pending.is_empty() {
        unsafe {
            let _ = KillTimer(app.hwnd, TIMER_APPLY);
        }
    }
}

/// Look at a pending window again after the next pause (seconds). Drops it and
/// returns false if there is none left.
fn retry_pending(app: &mut App, id: isize, pauses: &[u64]) -> bool {
    let Some(p) = app.pending.get_mut(&id) else {
        return false;
    };
    match pauses.get(p.tries) {
        Some(secs) => {
            p.tries += 1;
            p.due = Instant::now() + Duration::from_secs(*secs);
            true
        }
        None => {
            app.pending.remove(&id);
            false
        }
    }
}

/// Periodic fallback scan: catches windows whose events were missed or that
/// became usable (visible, titled) only later.
fn scan_unhandled(app: &mut App) {
    if !is_watching(app, Instant::now()) {
        unsafe {
            let _ = KillTimer(app.hwnd, TIMER_SCAN);
        }
        return;
    }
    app.handled.retain(|&id| winapi::exists(id));
    app.later.retain(|&id, _| winapi::exists(id));
    app.layouts.retain_windows(winapi::exists);
    let new = winapi::new_windows(|id| app.handled.contains(&id) || app.pending.contains_key(&id));
    if !new.is_empty() {
        let now = Instant::now();
        for id in new {
            queue(app, id, Pending::at(now));
        }
        process_pending(app);
    }
}

// --------------------------------------------------------------- updater ----

fn start_update_check(source: UpdateSource) {
    let Some(running) = Running::start(&UPDATE_RUNNING) else {
        return;
    };
    let Some(exe) = with_app(|app| app.exe.clone()) else {
        return;
    };
    set_update_status(UpdateStatus::Checking);
    std::thread::spawn(move || {
        let _running = running;
        if std::panic::catch_unwind(|| update_flow(source, &exe)).is_err() {
            set_update_status(UpdateStatus::Failed("unerwarteter Fehler".into()));
        }
    });
}

/// Only a successful check counts for the "once a day" rule.
fn on_update_result(app: &mut App, ok: bool, auto: bool) {
    if ok {
        app.cfg.last_update_check = logger::now_secs();
        save_config(app);
        publish(app, false);
    } else if auto && app.update_retries < UPDATE_RETRIES {
        app.update_retries += 1;
        unsafe {
            SetTimer(app.hwnd, TIMER_UPDATE, UPDATE_RETRY_MS, None);
        }
    }
}

fn set_update_status(status: UpdateStatus) {
    bridge().update(|s| s.update = status);
}

fn update_flow(source: UpdateSource, exe: &std::path::Path) {
    // The GUI shows results itself; message boxes are for the tray menu only.
    let manual = source == UpdateSource::Tray;
    let result = updater::check(APP_VERSION);
    unsafe {
        let _ = PostMessageW(
            hwnd_from(MAIN_HWND.load(Ordering::SeqCst)),
            WM_APP_UPDATE_RESULT,
            WPARAM(usize::from(result.is_ok())),
            LPARAM(isize::from(source == UpdateSource::Auto)),
        );
    }
    let update = match result {
        Ok(Some(u)) => u,
        Ok(None) => {
            log_info!("Kein Update verfügbar");
            set_update_status(UpdateStatus::UpToDate);
            if manual {
                message_box(
                    &format!("Sie verwenden bereits die aktuelle Version ({APP_VERSION})."),
                    APP_NAME,
                    MB_OK | MB_ICONINFORMATION,
                );
            }
            return;
        }
        Err(e) => {
            log_warn!("Update-Prüfung: {e}");
            set_update_status(UpdateStatus::Failed(e.clone()));
            if manual {
                message_box(&e, APP_NAME, MB_OK | MB_ICONWARNING);
            }
            return;
        }
    };
    set_update_status(UpdateStatus::Available(update.version.clone()));
    let q = format!(
        "Eine neue Version von WindowKeeper ist verfügbar: {} (installiert: {APP_VERSION}).\n\n\
         Jetzt herunterladen und installieren? WindowKeeper startet danach neu.",
        update.version
    );
    if message_box(&q, "WindowKeeper – Update", MB_YESNO | MB_ICONQUESTION) != IDYES {
        return;
    }
    set_update_status(UpdateStatus::Checking);
    let new_file = updater::new_path(exe);
    let result = updater::download_verified(&update, &new_file)
        .and_then(|()| updater::install(exe, &new_file, &["--restarted"], UPDATE_WATCH));
    match result {
        Ok(()) => {
            log_info!("Update auf {} installiert, Neustart", update.version);
            let main = MAIN_HWND.load(Ordering::SeqCst);
            unsafe {
                let _ = PostMessageW(hwnd_from(main), WM_APP_QUIT, WPARAM(0), LPARAM(0));
            }
        }
        Err(e) => {
            log_error!("Update fehlgeschlagen: {e}");
            set_update_status(UpdateStatus::Failed(e.clone()));
            message_box(
                &format!("Das Update konnte nicht installiert werden:\n{e}"),
                APP_NAME,
                MB_OK | MB_ICONERROR,
            );
        }
    }
}

// ---------------------------------------------------------------- wndproc ----

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let handled =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handle(hwnd, msg, wp, lp)));
    match handled {
        Ok(Some(r)) => r,
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

fn handle(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    match msg {
        WM_APP_TRAY => {
            let v4 = TRAY_V4.load(Ordering::SeqCst);
            match decode(lp.0, v4) {
                TrayAction::ShowMenu => show_menu(hwnd, if v4 { tray_anchor(wp.0) } else { None }),
                TrayAction::OpenOverview => open_gui(),
                TrayAction::Ignore => {}
            }
            Some(LRESULT(0))
        }
        WM_APP_COMMAND => {
            on_command(hwnd, wp.0, lp.0 as usize);
            Some(LRESULT(0))
        }
        WM_APP_UI => {
            for cmd in bridge().take_commands() {
                handle_ui_command(cmd);
            }
            Some(LRESULT(0))
        }
        WM_APP_UPDATE_RESULT => {
            with_app(|app| on_update_result(app, wp.0 != 0, lp.0 != 0));
            Some(LRESULT(0))
        }
        WM_DISPLAYCHANGE => {
            // Sent, not posted: it can arrive while the state is in use.
            unsafe {
                let _ = PostMessageW(hwnd, WM_APP_DISPLAY, WPARAM(0), LPARAM(0));
            }
            None
        }
        WM_APP_DISPLAY => {
            with_app(on_display_change);
            Some(LRESULT(0))
        }
        WM_POWERBROADCAST => {
            let on = match wp.0 as u32 {
                PBT_APMSUSPEND => Some(false),
                PBT_APMRESUMESUSPEND => Some(true),
                PBT_POWERSETTINGCHANGE => unsafe { winapi::screens_on(lp) },
                _ => None,
            };
            if let Some(on) = on {
                unsafe {
                    let _ = PostMessageW(hwnd, WM_APP_SCREENS, WPARAM(on.into()), LPARAM(0));
                }
            }
            None
        }
        WM_APP_SCREENS => {
            with_app(|app| on_screens(app, wp.0 != 0));
            Some(LRESULT(0))
        }
        WM_APP_WINEVENT => {
            let event = wp.0 as u32;
            with_app(|app| on_win_event(app, event, lp.0));
            Some(LRESULT(0))
        }
        WM_TIMER => {
            let id = wp.0;
            with_app(|app| match id {
                TIMER_APPLY => process_pending(app),
                TIMER_TRAY => tray_check(app),
                TIMER_VERIFY => process_verify(app),
                TIMER_SCAN => scan_unhandled(app),
                TIMER_DISPLAY => on_display_settled(app),
                TIMER_SEEN => {
                    if app.standby.missed_on(Instant::now(), winapi::idle_time()) {
                        on_screens(app, true);
                    }
                    note_windows(app);
                }
                TIMER_WATCH_END => {
                    unsafe {
                        let _ = KillTimer(app.hwnd, TIMER_WATCH_END);
                        let _ = KillTimer(app.hwnd, TIMER_SCAN);
                    }
                    app.watch_until = None;
                    app.pending.clear();
                    log_info!("Beobachtung später Fenster beendet");
                    publish(app, false);
                }
                _ => {}
            });
            if id == TIMER_UPDATE {
                unsafe {
                    let _ = KillTimer(hwnd, TIMER_UPDATE);
                }
                start_update_check(UpdateSource::Auto);
            }
            Some(LRESULT(0))
        }
        WM_APP_QUIT | WM_CLOSE => {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            Some(LRESULT(0))
        }
        WM_DESTROY => {
            with_app(|app| unsafe {
                for h in app.hooks.drain(..) {
                    let _ = UnhookWinEvent(h);
                }
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid(app));
                let _ = DestroyIcon(app.hicon);
            });
            unsafe { PostQuitMessage(0) };
            Some(LRESULT(0))
        }
        m if m != 0 && with_app(|a| a.taskbar_created == m).unwrap_or(false) => {
            // Explorer restarted: re-add the tray icon.
            with_app(|app| tray_add(app));
            Some(LRESULT(0))
        }
        _ => None,
    }
}
