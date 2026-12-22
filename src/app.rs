//! Tray application: hidden message window, WinEvent hooks, timers, menu.

use crate::config::Config;
use crate::geometry::{MonitorDesc, Placement, ShowState};
use crate::layout::{Assigned, Change, Entry, EntryRef, Fit};
use crate::layouts::Layouts;
use crate::matching::{Claim, Identity};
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

const TIMER_APPLY: usize = 2;
const TIMER_UPDATE: usize = 4;
const TIMER_WATCH_END: usize = 5;
const TIMER_TRAY: usize = 6;
const TIMER_VERIFY: usize = 7;
const TIMER_SCAN: usize = 8;
const TIMER_DISPLAY: usize = 9;

/// Re-check delays (ms) after a restore: apps like Teams, Outlook or Edge
/// often move their window again after it appeared.
const VERIFY_DELAYS_MS: [u64; 7] = [1500, 3000, 6000, 12000, 20000, 35000, 60000];
/// Only the first checks move a window back. The later ones merely notice that
/// a slowly loading window belongs to a different saved entry.
const REAPPLY_CHECKS: usize = 5;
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
    /// Whether it is minimized is up to the user.
    keep_state: bool,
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
    /// soon as they show up.
    later: HashSet<isize>,
    /// Layout the user chose or saved last with these monitors.
    chosen: HashMap<Vec<String>, String>,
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

// ---------------------------------------------------------------- entry ----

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
    let (cfg, broken) = Config::load_or_default(&cfg_path);
    if broken {
        log_warn!("config.toml war ungültig und wurde als .bad gesichert");
    }
    if !cfg_path.exists() {
        let _ = cfg.save(&cfg_path);
    }
    let layout_path = data_dir.join("layout.json");
    let state_path = data_dir.join("state.json");
    let state = RunState::load(&state_path);
    let layouts = match Layouts::load(&layout_path) {
        Ok(l) => l,
        Err(e) => {
            if layout_path.exists() {
                log_warn!("layout.json unlesbar ({e}), wird gesichert");
                let _ = std::fs::rename(&layout_path, layout_path.with_extension("json.bad"));
            }
            Layouts::default()
        }
    };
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
            later: HashSet::new(),
            chosen: HashMap::new(),
        };
        APP.with(|a| *a.borrow_mut() = Some(app));

        with_app(|app| {
            app.last_saved = app.layouts.to_json();
            tray_add(app);
            install_hooks(app);
            SetTimer(app.hwnd, TIMER_TRAY, 30_000, None);
            // Startup: restore, start watching for late/new windows, and
            // optionally launch saved apps that are not running yet.
            // After an update in the middle of the day everything stays as it is.
            let starting = !restarted || winapi::shell_age().is_none_or(|a| a < LOGIN_PHASE);
            if starting {
                if let Some(best) = better_layout(app, &winapi::monitors()) {
                    app.layouts.switch(best);
                    write_layout(app);
                    log_info!(
                        "Layout „{}“ passt zu den Monitoren",
                        app.layouts.active.label()
                    );
                }
                let n = restore(app, false);
                log_info!("Start-Wiederherstellung: {n} Fenster");
            } else {
                adopt(app);
                app.fit = app.layouts.active.fit(&winapi::monitors());
                log_info!("Neustart nach Update: Fenster bleiben an ihrem Platz");
            }
            refresh_watch_timers(app);
            if app.cfg.launch_on_start && starting && !app.layouts.active.is_empty() {
                let mons = winapi::monitors();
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
    if MENU_OPEN.swap(true, Ordering::SeqCst) {
        return;
    }
    show_menu_inner(hwnd, anchor);
    MENU_OPEN.store(false, Ordering::SeqCst);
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
            with_app(|app| {
                let n = snapshot(app);
                balloon(app, &format!("Layout gespeichert ({n} Fenster)."));
            });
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
            with_app(|app| {
                if app.layouts.add(&name) {
                    let n = snapshot(app);
                    // Before that it was only a copy, nothing to go back to.
                    app.layouts.active.undo = None;
                    write_layout(app);
                    log_info!("Neues Layout „{}“", app.layouts.active.label());
                    b.notify(format!("Neues Layout gespeichert ({n} Fenster)."));
                } else {
                    b.notify("Das Layout konnte nicht angelegt werden.");
                }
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
    if place(app, live[li].hwnd, idx, &mons, false) {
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
            if is_watching(app, now) && !app.handled.contains(&id) {
                queue(app, id, Pending::at(now + Duration::from_millis(600)));
            }
        }
        EVENT_SYSTEM_MINIMIZEEND => {
            if app.later.contains(&id) {
                queue(app, id, Pending::at(now + Duration::from_millis(150)));
            }
        }
        EVENT_SYSTEM_MOVESIZEEND => {
            // The user took over this window.
            app.handled.insert(id);
            app.later.remove(&id);
            app.pending.remove(&id);
            app.verify.remove(&id);
        }
        EVENT_OBJECT_DESTROY | EVENT_OBJECT_HIDE => {
            if event == EVENT_OBJECT_DESTROY {
                app.handled.remove(&id);
                app.later.remove(&id);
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
    let n = live.len();
    // The current positions are the wanted ones now: stop moving windows.
    app.verify.clear();
    app.pending.clear();
    let ids: Vec<isize> = live.iter().map(|l| l.hwnd).collect();
    let entries: Vec<Entry> = live.into_iter().map(|l| l.entry).collect();
    app.handled.extend(&ids);
    app.later.retain(|id| !ids.contains(id));
    let layout = &mut app.layouts.active;
    layout.capture(&ids, entries, &mons, logger::now_secs());
    app.fit = layout.fit(&mons);
    remember_choice(app, &mons);
    write_layout(app);
    mark_saved(app);
    refresh_watch_timers(app);
    publish(app, false);
    n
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

/// Put a window at the place of a saved entry and keep an eye on it. Returns
/// false if Windows refuses (e.g. windows of elevated apps).
///
/// With `keep_state` a minimized window stays minimized, an open one stays open
/// and full screen stays full screen.
fn place(app: &mut App, id: isize, entry: usize, mons: &[MonitorDesc], keep_state: bool) -> bool {
    app.handled.insert(id);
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
    let mut placement = app.layouts.active.windows[entry].placement.clone();
    if keep_state {
        if winapi::is_full_screen(id, mons) {
            app.pending.remove(&id);
            return false;
        }
        placement = placement.keeping(winapi::is_minimized(id));
    }
    match winapi::apply(id, &placement, mons) {
        Applied::Done => {
            app.pending.remove(&id);
            if keep_state && placement.state == ShowState::Minimized {
                // Some apps open at the place they had before, and the size may
                // be off on a monitor with another scaling: check again then.
                app.later.insert(id);
            }
            schedule_verify(app, id, placement, keep_state);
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
                    app.later.insert(id);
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
    let n = restore(app, false);
    log_info!("Manuelle Wiederherstellung: {n} Fenster");
    n
}

/// Apply the saved layout to all matching windows. Returns how many were applied.
/// For `keep_state` see [`place`].
fn restore(app: &mut App, keep_state: bool) -> usize {
    let mons = winapi::monitors();
    app.fit = app.layouts.active.fit(&mons);
    if mons.is_empty() || app.layouts.active.is_empty() {
        return 0;
    }
    let live = winapi::enumerate(&mons);
    let handles: Vec<isize> = live.iter().map(|l| l.hwnd).collect();
    app.later.extend(&app.handled);
    app.later
        .retain(|id| !handles.contains(id) && winapi::exists(*id));
    app.handled.retain(|id| handles.contains(id));
    let ids: Vec<_> = live.iter().map(|l| l.entry.identity.clone()).collect();
    let layout = &app.layouts.active;
    let matches = layout.restore_plan_claimed(&ids, &layout.known_claims(&handles));
    let mut n = 0;
    for (l, m) in live.iter().zip(&matches) {
        if let Some(si) = m {
            n += usize::from(place(app, l.hwnd, *si, &mons, keep_state));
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
    }
    let n = restore(app, automatic);
    log_info!(
        "Layout „{}“ aktiviert: {n} Fenster",
        app.layouts.active.label()
    );
    n
}

// -------------------------------------------------------------- monitors ----

/// Identifies a set of monitors, whatever their order and resolution.
fn monitor_key(mons: &[MonitorDesc]) -> Vec<String> {
    let id = |m: &MonitorDesc| {
        if m.device_id.is_empty() {
            m.gdi_name.clone()
        } else {
            m.device_id.clone()
        }
    };
    let mut key: Vec<String> = mons.iter().map(id).collect();
    key.sort();
    key
}

/// The user wants the active layout with these monitors.
fn remember_choice(app: &mut App, mons: &[MonitorDesc]) {
    let name = app.layouts.active.label().to_string();
    app.chosen.insert(monitor_key(mons), name);
}

/// The layout to change to because of the monitors, if any: the one the user
/// chose with them before, else the one that suits them best.
fn better_layout(app: &App, mons: &[MonitorDesc]) -> Option<usize> {
    if !app.cfg.follow_monitors {
        return None;
    }
    app.chosen
        .get(&monitor_key(mons))
        .and_then(|name| app.layouts.index_of(name))
        .or_else(|| app.layouts.best_for(mons))
        .filter(|&i| i != app.layouts.position)
}

/// A monitor was attached, removed or changed.
fn on_display_change(app: &mut App) {
    let fit = app.layouts.active.fit(&winapi::monitors());
    if fit < app.fit {
        app.fit = fit;
        if app.cfg.follow_monitors {
            // Windows takes care of the windows of a removed monitor. They are
            // put back when it returns.
            app.verify.clear();
        }
    }
    unsafe {
        SetTimer(app.hwnd, TIMER_DISPLAY, DISPLAY_SETTLE_MS, None);
    }
    publish(app, false);
}

/// The monitors have not changed for a moment: put the windows in order if the
/// saved layout is of use again, e.g. after docking or waking up.
fn on_display_settled(app: &mut App) {
    unsafe {
        let _ = KillTimer(app.hwnd, TIMER_DISPLAY);
    }
    if !app.cfg.follow_monitors {
        return;
    }
    let mons = winapi::monitors();
    if let Some(best) = better_layout(app, &mons) {
        let n = switch_layout(app, best, true);
        balloon(app, &switched_text(app, n));
    } else if app.layouts.active.fit(&mons) > app.fit {
        let n = restore(app, true);
        log_info!("Monitore gewechselt: {n} Fenster wiederhergestellt");
    } else {
        log_info!("Monitore gewechselt: nichts zu tun");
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
fn schedule_verify(app: &mut App, hwnd: isize, placement: Placement, keep_state: bool) {
    if app.verify.is_empty() {
        unsafe {
            SetTimer(app.hwnd, TIMER_VERIFY, 500, None);
        }
    }
    let due = Instant::now() + Duration::from_millis(VERIFY_DELAYS_MS[0]);
    app.verify.insert(
        hwnd,
        Verify {
            due,
            done: 0,
            busy: 0,
            // Opened by the user from now on: leave it open.
            confirmed: keep_state && placement.state == ShowState::Minimized,
            placement,
            moved_back: false,
            keep_state,
        },
    );
}

fn process_verify(app: &mut App) {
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
            let entry = live.iter().position(|l| l.hwnd == id).and_then(|i| plan[i]);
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
        if v.keep_state {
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
    if winapi::is_applied(id, &v.placement, mons) {
        v.confirmed = true;
    } else if reassigned || v.done < REAPPLY_CHECKS {
        if v.moved_back && winapi::is_foreground(id) {
            // Moved away again while in use: that is the user, not the app.
            return None;
        }
        let before = winapi::window_rect(id);
        match winapi::apply(id, &v.placement, mons) {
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
            match app.layouts.active.claims.get(&l.hwnd) {
                Some(a) if !a.certain && (new || app.verify.contains_key(&l.hwnd)) => {
                    Claim::Soft(a.entry)
                }
                None if new => Claim::Free,
                a => Claim::Settled(a.map(|a| a.entry)),
            }
        })
        .collect();
    app.layouts.active.restore_plan_claimed(&ids, &claims)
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
            match found.and_then(|i| matches[i]) {
                Some(si) => {
                    let first = app.pending.get(&id).is_none_or(|p| p.busy == 0);
                    let keep_state = app.later.remove(&id);
                    if place(app, id, si, &mons, keep_state) {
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
    app.later.retain(|&id| winapi::exists(id));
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
    if UPDATE_RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let Some(exe) = with_app(|app| app.exe.clone()) else {
        UPDATE_RUNNING.store(false, Ordering::SeqCst);
        return;
    };
    bridge().update(|s| s.update = UpdateStatus::Checking);
    std::thread::spawn(move || {
        update_flow(source, &exe);
        UPDATE_RUNNING.store(false, Ordering::SeqCst);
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
    let result = updater::download_verified(&update, &new_file).and_then(|()| {
        updater::swap_in(exe, &new_file)?;
        std::process::Command::new(exe)
            .arg("--restarted")
            .spawn()
            .map_err(|e| format!("Neustart fehlgeschlagen: {e}"))?;
        Ok(())
    });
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
