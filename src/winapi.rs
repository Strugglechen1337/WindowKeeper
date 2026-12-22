//! Thin Win32 layer: monitors, window enumeration and placement.

use crate::filter::{should_track, WindowFacts};
use crate::geometry::{
    monitor_for_rect, resolve, resolve_back, MonitorDesc, MonitorRef, Placement, Rect, ShowState,
};
use crate::layout::Entry;
use crate::matching::Identity;
use std::collections::HashMap;
use std::ffi::c_void;
use std::path::PathBuf;
use std::time::Duration;
use windows::core::{GUID, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, SetLastError, BOOL, ERROR_ACCESS_DENIED,
    ERROR_INVALID_WINDOW_HANDLE, FILETIME, HANDLE, HWND, LPARAM, RECT, WIN32_ERROR, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayDevicesW, EnumDisplayMonitors, GetMonitorInfoW, DISPLAY_DEVICEW, HDC, HMONITOR,
    MONITORINFO, MONITORINFOEXW,
};
use windows::Win32::Storage::Packaging::Appx::{
    GetPackagePathByFullName, GetPackagesByPackageFamily,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Power::{RegisterPowerSettingNotification, POWERBROADCAST_SETTING};
use windows::Win32::System::SystemInformation::{GetSystemTimeAsFileTime, GetTickCount};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, GetProcessTimes, OpenProcess, QueryFullProcessImageNameW,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetForegroundWindow, GetGUIThreadInfo, GetShellWindow, GetWindow,
    GetWindowLongW, GetWindowPlacement, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId,
    IsHungAppWindow, IsIconic, IsWindow, IsWindowVisible, IsZoomed, SendMessageTimeoutW,
    SetWindowPlacement, SetWindowPos, ShowWindow, DEVICE_NOTIFY_WINDOW_HANDLE, GUITHREADINFO,
    GUI_INMOVESIZE, GWL_EXSTYLE, GWL_STYLE, GW_OWNER, SET_WINDOW_POS_FLAGS, SMTO_ABORTIFHUNG,
    SMTO_BLOCK, SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOZORDER, SW_SHOWMAXIMIZED,
    SW_SHOWMINIMIZED, SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE, WINDOWPLACEMENT,
    WINDOWPLACEMENT_FLAGS, WM_NULL, WPF_RESTORETOMAXIMIZED, WS_CAPTION, WS_EX_APPWINDOW,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};

/// A tracked live window together with its current saved-form entry.
pub struct Live {
    pub hwnd: isize,
    pub entry: Entry,
}

pub fn hwnd_from(id: isize) -> HWND {
    HWND(id as *mut c_void)
}

/// Enable per-monitor DPI awareness v2 (all coordinates are physical pixels).
pub fn set_dpi_awareness() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

fn to_rect(r: &RECT) -> Rect {
    Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top)
}

fn describe_monitor(hmon: HMONITOR) -> Option<MonitorDesc> {
    let mut mi = MONITORINFOEXW::default();
    mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    unsafe {
        if !GetMonitorInfoW(hmon, &mut mi as *mut MONITORINFOEXW as *mut MONITORINFO).as_bool() {
            return None;
        }
    }
    let gdi_name = from_wide(&mi.szDevice);
    let mut dpi_x = 96u32;
    let mut dpi_y = 96u32;
    unsafe {
        let _ = GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
    }
    // Stable device interface path of the attached display.
    let mut dd = DISPLAY_DEVICEW {
        cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
        ..Default::default()
    };
    let device_id = unsafe {
        if EnumDisplayDevicesW(PCWSTR(mi.szDevice.as_ptr()), 0, &mut dd, 1).as_bool() {
            from_wide(&dd.DeviceID)
        } else {
            String::new()
        }
    };
    // Adapter description.
    let mut adapter = String::new();
    for i in 0..16 {
        let mut ad = DISPLAY_DEVICEW {
            cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        unsafe {
            if !EnumDisplayDevicesW(PCWSTR::null(), i, &mut ad, 0).as_bool() {
                break;
            }
        }
        if from_wide(&ad.DeviceName).eq_ignore_ascii_case(&gdi_name) {
            adapter = from_wide(&ad.DeviceString);
            break;
        }
    }
    Some(MonitorDesc {
        device_id,
        gdi_name,
        adapter,
        rect: to_rect(&mi.monitorInfo.rcMonitor),
        work: to_rect(&mi.monitorInfo.rcWork),
        dpi: dpi_x.max(1),
        primary: mi.monitorInfo.dwFlags & 1 != 0,
    })
}

/// All currently attached monitors.
pub fn monitors() -> Vec<MonitorDesc> {
    unsafe extern "system" fn cb(hmon: HMONITOR, _: HDC, _: *mut RECT, lp: LPARAM) -> BOOL {
        let v = &mut *(lp.0 as *mut Vec<MonitorDesc>);
        if let Some(d) = describe_monitor(hmon) {
            v.push(d);
        }
        BOOL(1)
    }
    let mut v: Vec<MonitorDesc> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

/// True if the monitors still are as in `mons`. Much cheaper than [`monitors`].
pub fn unchanged(mons: &[MonitorDesc]) -> bool {
    struct Ctx<'a> {
        mons: &'a [MonitorDesc],
        found: usize,
        same: bool,
    }
    unsafe extern "system" fn cb(hmon: HMONITOR, _: HDC, _: *mut RECT, lp: LPARAM) -> BOOL {
        let ctx = &mut *(lp.0 as *mut Ctx);
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        let ok = GetMonitorInfoW(hmon, &mut mi as *mut MONITORINFOEXW as *mut MONITORINFO);
        let (rect, work) = (
            to_rect(&mi.monitorInfo.rcMonitor),
            to_rect(&mi.monitorInfo.rcWork),
        );
        let name = from_wide(&mi.szDevice);
        ctx.found += 1;
        ctx.same &= ok.as_bool()
            && ctx
                .mons
                .iter()
                .any(|m| m.rect == rect && m.work == work && m.gdi_name == name);
        BOOL(1)
    }
    let mut ctx = Ctx {
        mons,
        found: 0,
        same: true,
    };
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut ctx as *mut Ctx as isize));
    }
    ctx.same && ctx.found == mons.len()
}

/// `GUID_SESSION_DISPLAY_STATUS`: the screens were turned on or off.
const SCREENS: GUID = GUID::from_u128(0x2b84c20e_ad23_4ddf_93db_05ffbd7efca5);

/// Have Windows report to `hwnd` when the screens are turned on or off.
pub fn watch_screens(hwnd: HWND) -> bool {
    unsafe {
        RegisterPowerSettingNotification(HANDLE(hwnd.0), &SCREENS, DEVICE_NOTIFY_WINDOW_HANDLE)
            .is_ok()
    }
}

/// Read such a report (`PBT_POWERSETTINGCHANGE`): whether the screens are on.
///
/// # Safety
/// `lp` must be the parameter of that message.
pub unsafe fn screens_on(lp: LPARAM) -> Option<bool> {
    let s = (lp.0 as *const POWERBROADCAST_SETTING).as_ref()?;
    // 0 = off, 1 = on, 2 = dimmed.
    (s.PowerSetting == SCREENS && s.DataLength >= 1).then_some(s.Data[0] != 0)
}

/// Time since the last key press or mouse movement.
pub fn idle_time() -> Duration {
    let mut info = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    unsafe {
        if !GetLastInputInfo(&mut info).as_bool() {
            return Duration::MAX;
        }
        Duration::from_millis(GetTickCount().wrapping_sub(info.dwTime).into())
    }
}

/// Offset between workspace coordinates (used by WINDOWPLACEMENT) and screen
/// coordinates: the primary monitor's taskbar offset.
fn workspace_offset(mons: &[MonitorDesc]) -> (i32, i32) {
    mons.iter()
        .find(|m| m.primary)
        .map(|m| (m.work.x - m.rect.x, m.work.y - m.rect.y))
        .unwrap_or((0, 0))
}

fn process_path(pid: u32, cache: &mut HashMap<u32, Option<String>>) -> Option<String> {
    cache
        .entry(pid)
        .or_insert_with(|| unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let mut buf = vec![0u16; 1024];
            let mut len = buf.len() as u32;
            let r = QueryFullProcessImageNameW(
                h,
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &mut len,
            );
            let _ = CloseHandle(h);
            r.ok()?;
            Some(String::from_utf16_lossy(&buf[..len as usize]))
        })
        .clone()
}

fn placement_of(hwnd: HWND) -> Option<WINDOWPLACEMENT> {
    let mut wp = WINDOWPLACEMENT {
        length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    unsafe { GetWindowPlacement(hwnd, &mut wp).ok()? };
    Some(wp)
}

/// Tool windows, tooltips, menus and dialogs are never tracked. This looks at
/// the window styles only and is cheap enough for every window event.
pub fn is_main_window(hwnd: HWND) -> bool {
    unsafe {
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        ex & WS_EX_APPWINDOW.0 != 0
            || (ex & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) == 0
                && GetWindow(hwnd, GW_OWNER).map_or(true, |o| o.0.is_null()))
    }
}

/// What is known about a tracked window before looking at its process.
struct Tracked {
    facts: WindowFacts,
    pid: u32,
    placement: WINDOWPLACEMENT,
    rect: Rect,
}

fn track(hwnd: HWND) -> Option<Tracked> {
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || !is_main_window(hwnd) {
            return None;
        }
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        let hung = IsHungAppWindow(hwnd).as_bool();
        let mut facts = WindowFacts {
            visible: true,
            tool_window: ex & WS_EX_TOOLWINDOW.0 != 0,
            app_window_flag: ex & WS_EX_APPWINDOW.0 != 0,
            no_activate: ex & WS_EX_NOACTIVATE.0 != 0,
            cloaked: is_cloaked(hwnd),
            hung,
            has_owner: GetWindow(hwnd, GW_OWNER)
                .map(|h| !h.0.is_null())
                .unwrap_or(false),
            ..Default::default()
        };
        if facts.cloaked || facts.hung {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        facts.own_process = pid == GetCurrentProcessId();
        let mut cls = [0u16; 256];
        let n = GetClassNameW(hwnd, &mut cls);
        facts.class_name = String::from_utf16_lossy(&cls[..n.max(0) as usize]);
        let mut title = [0u16; 512];
        let n = GetWindowTextW(hwnd, &mut title);
        facts.title = String::from_utf16_lossy(&title[..n.max(0) as usize]);
        let mut wr = RECT::default();
        GetWindowRect(hwnd, &mut wr).ok()?;
        let wp = placement_of(hwnd)?;
        let rect = to_rect(&wr);
        let size = if wp.showCmd == SW_SHOWMINIMIZED.0 as u32 {
            to_rect(&wp.rcNormalPosition)
        } else {
            rect
        };
        facts.width = size.w;
        facts.height = size.h;
        should_track(&facts).then_some(Tracked {
            facts,
            pid,
            placement: wp,
            rect,
        })
    }
}

/// Build the saved-form entry of a window if it is a tracked application window.
fn describe_window(
    hwnd: HWND,
    mons: &[MonitorDesc],
    cache: &mut HashMap<u32, Option<String>>,
) -> Option<Entry> {
    let t = track(hwnd)?;
    let exe_path = process_path(t.pid, cache)?;
    let placement = current_placement(&t, mons)?;
    Some(Entry {
        identity: Identity {
            exe_path,
            class_name: t.facts.class_name,
            title: t.facts.title,
        },
        placement,
        ignored: false,
        launch: true,
    })
}

fn current_placement(t: &Tracked, mons: &[MonitorDesc]) -> Option<Placement> {
    let wp = &t.placement;
    let state = if wp.showCmd == SW_SHOWMINIMIZED.0 as u32 {
        ShowState::Minimized
    } else if wp.showCmd == SW_SHOWMAXIMIZED.0 as u32 {
        ShowState::Maximized
    } else {
        ShowState::Normal
    };
    // Normal windows: exact screen rect. Others: workspace rect -> screen.
    let rect = if state == ShowState::Normal {
        t.rect
    } else {
        let (off_x, off_y) = workspace_offset(mons);
        let ws = to_rect(&wp.rcNormalPosition);
        Rect::new(ws.x + off_x, ws.y + off_y, ws.w, ws.h)
    };
    let probe = if state == ShowState::Maximized {
        t.rect
    } else {
        rect
    };
    let mon = monitor_for_rect(&probe, mons)?;
    Some(Placement {
        state,
        restore_maximized: state == ShowState::Minimized
            && wp.flags.0 & WPF_RESTORETOMAXIMIZED.0 != 0,
        rect,
        monitor: MonitorRef::from_desc(mon),
    })
}

/// Where a tracked window is right now.
pub fn placement(id: isize, mons: &[MonitorDesc]) -> Option<Placement> {
    current_placement(&track(hwnd_from(id))?, mons)
}

/// Where all tracked windows are. Cheaper than [`enumerate`], because it does
/// not look at their programs.
pub fn placements(mons: &[MonitorDesc]) -> Vec<(isize, Placement)> {
    visible_windows()
        .into_iter()
        .filter_map(|id| Some((id, placement(id, mons)?)))
        .collect()
}

/// Program, class and title of any existing window, even if it is hidden.
pub fn identity(id: isize) -> Option<Identity> {
    let hwnd = hwnd_from(id);
    let mut pid = 0u32;
    let mut class = [0u16; 256];
    let mut title = [0u16; 512];
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || GetClassNameW(hwnd, &mut class) == 0 {
            return None;
        }
        GetWindowTextW(hwnd, &mut title);
    }
    Some(Identity {
        exe_path: process_path(pid, &mut HashMap::new())?,
        class_name: from_wide(&class),
        title: from_wide(&title),
    })
}

/// True if the window is an application window that can be saved and restored.
pub fn is_tracked(id: isize) -> bool {
    track(hwnd_from(id)).is_some()
}

fn visible_windows() -> Vec<isize> {
    unsafe extern "system" fn cb(hwnd: HWND, lp: LPARAM) -> BOOL {
        let v = &mut *(lp.0 as *mut Vec<isize>);
        if IsWindowVisible(hwnd).as_bool() {
            v.push(hwnd.0 as isize);
        }
        BOOL(1)
    }
    let mut v: Vec<isize> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

/// Tracked windows except those for which `known` is true. Much cheaper than
/// [`enumerate`], because known windows are skipped right away.
pub fn new_windows(known: impl Fn(isize) -> bool) -> Vec<isize> {
    let mut v = visible_windows();
    v.retain(|&id| !known(id) && is_tracked(id));
    v
}

/// True as long as the window exists.
pub fn exists(id: isize) -> bool {
    unsafe { IsWindow(hwnd_from(id)).as_bool() }
}

pub fn is_foreground(id: isize) -> bool {
    unsafe { GetForegroundWindow() == hwnd_from(id) }
}

/// Current window rectangle in screen coordinates.
pub fn window_rect(id: isize) -> Option<Rect> {
    let mut r = RECT::default();
    unsafe { GetWindowRect(hwnd_from(id), &mut r).ok()? };
    Some(to_rect(&r))
}

/// Enumerate all tracked top-level windows.
pub fn enumerate(mons: &[MonitorDesc]) -> Vec<Live> {
    struct Ctx<'a> {
        mons: &'a [MonitorDesc],
        cache: HashMap<u32, Option<String>>,
        out: Vec<Live>,
    }
    unsafe extern "system" fn cb(hwnd: HWND, lp: LPARAM) -> BOOL {
        let ctx = &mut *(lp.0 as *mut Ctx);
        if let Some(entry) = describe_window(hwnd, ctx.mons, &mut ctx.cache) {
            ctx.out.push(Live {
                hwnd: hwnd.0 as isize,
                entry,
            });
        }
        BOOL(1)
    }
    let mut ctx = Ctx {
        mons,
        cache: HashMap::new(),
        out: Vec::new(),
    };
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut Ctx as isize));
    }
    ctx.out
}

/// Programs with application windows that [`enumerate`] has to leave out right
/// now because they are busy or on another virtual desktop.
pub fn unreadable_exes() -> Vec<String> {
    unsafe extern "system" fn cb(hwnd: HWND, lp: LPARAM) -> BOOL {
        let pids = &mut *(lp.0 as *mut Vec<u32>);
        let mut title = [0u16; 2];
        if IsWindowVisible(hwnd).as_bool()
            && is_main_window(hwnd)
            && (is_cloaked(hwnd) || IsHungAppWindow(hwnd).as_bool())
            && GetWindowTextW(hwnd, &mut title) > 0
        {
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            pids.push(pid);
        }
        BOOL(1)
    }
    let mut pids: Vec<u32> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut pids as *mut _ as isize));
    }
    process_paths(pids)
}

fn process_paths(mut pids: Vec<u32>) -> Vec<String> {
    pids.sort_unstable();
    pids.dedup();
    let mut cache = HashMap::new();
    pids.into_iter()
        .filter_map(|p| process_path(p, &mut cache))
        .collect()
}

/// Hidden by Windows although "visible", e.g. on another virtual desktop.
fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    unsafe {
        let _ = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut c_void,
            std::mem::size_of::<u32>() as u32,
        );
    }
    cloaked != 0
}

/// Executable paths of all running processes this user may query.
pub fn running_exes() -> Vec<String> {
    let mut out = Vec::new();
    let mut cache = HashMap::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return out;
        };
        let mut pe = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = Process32FirstW(snap, &mut pe).is_ok();
        while more {
            out.extend(process_path(pe.th32ProcessID, &mut cache));
            more = Process32NextW(snap, &mut pe).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out
}

/// Executables that own a visible, titled application window. Unlike
/// [`enumerate`] this includes windows that are busy (hung) while starting.
pub fn windowed_exes() -> Vec<String> {
    unsafe extern "system" fn cb(hwnd: HWND, lp: LPARAM) -> BOOL {
        let pids = &mut *(lp.0 as *mut Vec<u32>);
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        let tool = ex & WS_EX_TOOLWINDOW.0 != 0 && ex & WS_EX_APPWINDOW.0 == 0;
        let mut title = [0u16; 2];
        if IsWindowVisible(hwnd).as_bool()
            && !is_cloaked(hwnd)
            && !tool
            && GetWindowTextW(hwnd, &mut title) > 0
        {
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            pids.push(pid);
        }
        BOOL(1)
    }
    let mut pids: Vec<u32> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut pids as *mut _ as isize));
    }
    process_paths(pids)
}

/// Install folder of a Store/MSIX package for the current user. The folder name
/// contains the version, so a saved path is outdated after every app update.
pub fn package_root(family: &str) -> Option<PathBuf> {
    let family: Vec<u16> = family.encode_utf16().chain(std::iter::once(0)).collect();
    let family = PCWSTR(family.as_ptr());
    unsafe {
        let (mut count, mut len) = (0u32, 0u32);
        let _ = GetPackagesByPackageFamily(family, &mut count, None, &mut len, PWSTR::null());
        if count == 0 || len == 0 {
            return None;
        }
        let mut names = vec![PWSTR::null(); count as usize];
        let mut buf = vec![0u16; len as usize];
        GetPackagesByPackageFamily(
            family,
            &mut count,
            Some(names.as_mut_ptr()),
            &mut len,
            PWSTR(buf.as_mut_ptr()),
        )
        .ok()
        .ok()?;
        let full = PCWSTR(names.first()?.0);
        let mut path = vec![0u16; 1024];
        let mut len = path.len() as u32;
        GetPackagePathByFullName(full, &mut len, PWSTR(path.as_mut_ptr()))
            .ok()
            .ok()?;
        Some(PathBuf::from(from_wide(&path)))
    }
}

/// How long the desktop shell (Explorer) is running, i.e. roughly the time
/// since login. `None` if there is no shell yet.
pub fn shell_age() -> Option<Duration> {
    let ticks = |t: FILETIME| ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64;
    unsafe {
        let shell = GetShellWindow();
        if shell.0.is_null() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(shell, Some(&mut pid));
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut created = FILETIME::default();
        let (mut a, mut b, mut c) = Default::default();
        let r = GetProcessTimes(h, &mut created, &mut a, &mut b, &mut c);
        let _ = CloseHandle(h);
        r.ok()?;
        let age = ticks(GetSystemTimeAsFileTime()).saturating_sub(ticks(created));
        Some(Duration::from_micros(age / 10))
    }
}

/// True if the window is currently minimized.
pub fn is_minimized(id: isize) -> bool {
    unsafe { IsIconic(hwnd_from(id)).as_bool() }
}

/// True for a window that covers a whole monitor, such as a video, a slide show
/// or a game.
pub fn is_full_screen(id: isize, mons: &[MonitorDesc]) -> bool {
    let hwnd = hwnd_from(id);
    unsafe {
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        let mut r = RECT::default();
        if style & WS_CAPTION.0 == WS_CAPTION.0
            || IsIconic(hwnd).as_bool()
            || GetWindowRect(hwnd, &mut r).is_err()
        {
            return false;
        }
        let r = to_rect(&r);
        // Maximized windows without a title bar only cover monitors without a taskbar.
        let zoomed = IsZoomed(hwnd).as_bool();
        mons.iter()
            .any(|m| r.covers(&m.rect) && !(zoomed && m.work == m.rect))
    }
}

fn to_ws_rect(r: &Rect, off: (i32, i32)) -> RECT {
    RECT {
        left: r.x - off.0,
        top: r.y - off.1,
        right: r.right() - off.0,
        bottom: r.bottom() - off.1,
    }
}

fn set_placement(hwnd: HWND, rect: &Rect, off: (i32, i32), cmd: i32, flags: u32) -> bool {
    let wp = WINDOWPLACEMENT {
        length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
        flags: WINDOWPLACEMENT_FLAGS(flags),
        showCmd: cmd as u32,
        ptMinPosition: windows::Win32::Foundation::POINT { x: -1, y: -1 },
        ptMaxPosition: windows::Win32::Foundation::POINT { x: -1, y: -1 },
        rcNormalPosition: to_ws_rect(rect, off),
    };
    unsafe { SetWindowPlacement(hwnd, &wp).is_ok() }
}

/// Rectangle for a placement. `back`: the window was there a moment ago, so it
/// goes exactly there again.
fn target(p: &Placement, mons: &[MonitorDesc], back: bool) -> Option<Rect> {
    if back {
        resolve_back(p, mons)
    } else {
        resolve(p, mons).map(|r| r.rect)
    }
}

/// True if the window already is where [`apply`] would put it.
pub fn is_applied(id: isize, p: &Placement, mons: &[MonitorDesc], back: bool) -> bool {
    target(p, mons, back).is_none_or(|rect| is_at(hwnd_from(id), p, &rect, mons))
}

fn is_at(hwnd: HWND, p: &Placement, rect: &Rect, mons: &[MonitorDesc]) -> bool {
    unsafe {
        match p.state {
            ShowState::Normal => {
                if IsIconic(hwnd).as_bool() || IsZoomed(hwnd).as_bool() {
                    return false;
                }
                let mut cur = RECT::default();
                GetWindowRect(hwnd, &mut cur).is_ok() && to_rect(&cur) == *rect
            }
            ShowState::Maximized => {
                if !IsZoomed(hwnd).as_bool() {
                    return false;
                }
                let mut cur = RECT::default();
                GetWindowRect(hwnd, &mut cur).is_ok()
                    && monitor_for_rect(&to_rect(&cur), mons)
                        .zip(monitor_for_rect(rect, mons))
                        .is_some_and(|(a, b)| a.gdi_name == b.gdi_name)
            }
            // Also where it opens again.
            ShowState::Minimized => {
                IsIconic(hwnd).as_bool()
                    && placement_of(hwnd).is_some_and(|wp| {
                        let max = wp.flags.0 & WPF_RESTORETOMAXIMIZED.0 != 0;
                        max == p.restore_maximized
                            && wp.rcNormalPosition == to_ws_rect(rect, workspace_offset(mons))
                    })
            }
        }
    }
}

/// Result of [`apply`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Applied {
    /// Moved successfully or already in place.
    Done,
    /// The app does not react right now (still loading), or the user is dragging
    /// the window; try again later.
    Busy,
    Failed,
}

/// How long an app may take to answer before it counts as busy.
const RESPONSE_MS: u32 = 150;

/// Moving a window waits for its app. Ask first, so that a busy app does not
/// block the tray icon and all other windows.
fn responds(hwnd: HWND) -> bool {
    unsafe {
        SetLastError(WIN32_ERROR(0));
        let r = SendMessageTimeoutW(
            hwnd,
            WM_NULL,
            WPARAM(0),
            LPARAM(0),
            // BLOCK: messages arriving meanwhile would restart the time limit.
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            RESPONSE_MS,
            None,
        );
        // Windows of elevated apps refuse the question: not busy, just locked.
        r.0 != 0
            || matches!(
                GetLastError(),
                ERROR_ACCESS_DENIED | ERROR_INVALID_WINDOW_HANDLE
            )
    }
}

/// True while the user is moving or resizing the window.
fn is_dragged(hwnd: HWND) -> bool {
    let mut info = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        GetGUIThreadInfo(GetWindowThreadProcessId(hwnd, None), &mut info).is_ok()
            && info.flags.0 & GUI_INMOVESIZE.0 != 0
            && info.hwndMoveSize == hwnd
    }
}

/// Apply a placement to a window (for `back` see [`target`]).
pub fn apply(id: isize, p: &Placement, mons: &[MonitorDesc], back: bool) -> Applied {
    let Some(rect) = target(p, mons, back) else {
        return Applied::Failed;
    };
    let hwnd = hwnd_from(id);
    if is_at(hwnd, p, &rect, mons) {
        return Applied::Done;
    }
    if !responds(hwnd) || is_dragged(hwnd) {
        return Applied::Busy;
    }
    if move_window(hwnd, p, &rect, mons) {
        Applied::Done
    } else {
        Applied::Failed
    }
}

fn move_window(hwnd: HWND, p: &Placement, rect: &Rect, mons: &[MonitorDesc]) -> bool {
    let off = workspace_offset(mons);
    unsafe {
        match p.state {
            ShowState::Normal => {
                if IsIconic(hwnd).as_bool() || IsZoomed(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                }
                // Twice: a DPI change on the first move may resize the window.
                for _ in 0..2 {
                    let mut cur = RECT::default();
                    if GetWindowRect(hwnd, &mut cur).is_ok() && to_rect(&cur) == *rect {
                        return true;
                    }
                    let flags: SET_WINDOW_POS_FLAGS =
                        SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
                    if SetWindowPos(hwnd, None, rect.x, rect.y, rect.w, rect.h, flags).is_err() {
                        return false;
                    }
                }
                true
            }
            ShowState::Maximized => {
                // Restore first so Windows reliably moves the window onto the target monitor.
                if IsZoomed(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                }
                let flags: SET_WINDOW_POS_FLAGS = SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
                let _ = SetWindowPos(hwnd, None, rect.x, rect.y, rect.w, rect.h, flags);
                set_placement(hwnd, rect, off, SW_SHOWMAXIMIZED.0, 0)
            }
            ShowState::Minimized => {
                let flags = if p.restore_maximized {
                    WPF_RESTORETOMAXIMIZED.0
                } else {
                    0
                };
                set_placement(hwnd, rect, off, SW_SHOWMINNOACTIVE.0, flags)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_about_the_screens() {
        let on = |guid: GUID, state: u8| {
            let s = POWERBROADCAST_SETTING {
                PowerSetting: guid,
                DataLength: 4,
                Data: [state],
            };
            unsafe { screens_on(LPARAM(&s as *const _ as isize)) }
        };
        assert_eq!(
            [0, 1, 2].map(|state| on(SCREENS, state)),
            [Some(false), Some(true), Some(true)]
        );
        assert_eq!(on(GUID::zeroed(), 0), None);
        assert_eq!(unsafe { screens_on(LPARAM(0)) }, None);
    }
}
