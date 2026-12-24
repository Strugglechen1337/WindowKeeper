//! Startup app launching: plans which saved applications should be started
//! (pure, testable) and spawns them staggered on Windows, including MSIX /
//! Microsoft Store apps (such as New Outlook `olk.exe` or New Teams).

use crate::layout::Layout;
use crate::matching::canonical_exe_key;
use crate::ui_model::exe_file_name;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// System/shell hosts and admin tools that should never be launched at startup.
/// They are only open by chance when the layout is saved.
const NON_LAUNCHABLE: &[&str] = &[
    "applicationframehost.exe",
    "explorer.exe",
    "shellexperiencehost.exe",
    "searchhost.exe",
    "startmenuexperiencehost.exe",
    "lockapp.exe",
    "textinputhost.exe",
    "taskmgr.exe",
    "mmc.exe",
    "regedit.exe",
    "perfmon.exe",
    "resmon.exe",
    "msconfig.exe",
    "msiexec.exe",
    "systemsettings.exe",
    "windowkeeper.exe",
    "windowkeeper-arm64.exe",
    // Only useful with the file, script or session they were started with.
    "rundll32.exe",
    "dllhost.exe",
    "conhost.exe",
    "openwith.exe",
    "mshta.exe",
    "wscript.exe",
    "cscript.exe",
    "java.exe",
    "javaw.exe",
    "python.exe",
    "pythonw.exe",
    "msedgewebview2.exe",
    "msrdc.exe",
    "wfica32.exe",
    "cdviewer.exe",
];

/// Apps that keep running without a window and answer another start by showing
/// it. Any other app without a window lives in the tray on purpose: starting it
/// again gains nothing and may only bring up an "already running" message.
const REOPENS_WINDOW: &[&str] = &[
    "msedge.exe",
    "chrome.exe",
    "brave.exe",
    "vivaldi.exe",
    "opera.exe",
    "outlook.exe",
    "olk.exe",
    "teams.exe",
    "ms-teams.exe",
];

/// Resolved launch method for a saved application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchTarget {
    /// Normal desktop executable or WindowsApps App Execution Alias.
    Exe(PathBuf),
    /// Packaged MSIX / Store app launched via `explorer.exe shell:AppsFolder\<aumid>`.
    AppsFolder(String),
}

/// Extracted metadata for an executable inside `...\WindowsApps\<PackageFullName>\...`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MsixInfo {
    pub package_family_name: String,
    pub package_root: PathBuf,
    pub exe_name: String,
}

/// True if this executable can be safely launched directly by WindowKeeper.
pub fn is_launchable_exe(path: &str) -> bool {
    let name = exe_file_name(path).trim();
    if name.is_empty() {
        return false;
    }
    !NON_LAUNCHABLE.iter().any(|&n| n.eq_ignore_ascii_case(name))
}

/// True if starting this app again while it runs without a window shows one.
pub fn reopens_window(path: &str) -> bool {
    let name = exe_file_name(path).trim();
    REOPENS_WINDOW.iter().any(|&n| n.eq_ignore_ascii_case(name))
}

/// Choose which executables from `layout` should be started at boot/startup.
///
/// Skips ignored entries, entries with `launch == false`, non-launchable
/// system hosts, and applications already present in `running_exes`. Each
/// application is returned at most once (deduplicated by canonical exe key).
pub fn plan_launches(layout: &Layout, running_exes: &[String]) -> Vec<String> {
    let mut seen: HashSet<String> = running_exes.iter().map(|p| canonical_exe_key(p)).collect();
    let mut plan = Vec::new();
    for e in &layout.windows {
        if e.ignored || !e.launch || !is_launchable_exe(&e.identity.exe_path) {
            continue;
        }
        let key = canonical_exe_key(&e.identity.exe_path);
        if seen.insert(key) {
            plan.push(e.identity.exe_path.clone());
        }
    }
    plan
}

/// Time after login in which apps with their own autostart (and apps Windows
/// reopens itself) get the chance to come up first.
pub const LOGIN_SETTLE: Duration = Duration::from_secs(20);
/// Minimum delay before the first launch.
const MIN_SETTLE: Duration = Duration::from_secs(2);
/// How long a running app without a window may take to show one.
pub const WINDOW_GRACE: Duration = Duration::from_secs(45);
/// How long after login Windows may take to start the apps in its autostart.
pub const AUTOSTART_GRACE: Duration = Duration::from_secs(120);

/// Delay before the first launch, given how long the desktop shell is running
/// (`None`: it is not up yet).
pub fn settle_delay(shell_age: Option<Duration>) -> Duration {
    LOGIN_SETTLE
        .saturating_sub(shell_age.unwrap_or_default())
        .max(MIN_SETTLE)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchDecision {
    /// The app already has a window.
    Skip,
    /// The app runs in the tray and stays there.
    Background,
    /// The app is starting by itself, wait for it.
    Wait,
    Launch,
}

/// Decide right before a launch. `running_for` is how long the process has been
/// seen without a window (`None`: not running). After [`WINDOW_GRACE`] the app
/// sits in the background; it is only launched again if that brings up its
/// window (`reopens`, see [`reopens_window`]). `autostart_due`: Windows is
/// still going to start the app itself.
pub fn decide_launch(
    has_window: bool,
    running_for: Option<Duration>,
    reopens: bool,
    autostart_due: bool,
) -> LaunchDecision {
    match running_for {
        _ if has_window => LaunchDecision::Skip,
        Some(t) if t < WINDOW_GRACE => LaunchDecision::Wait,
        Some(_) if !reopens => LaunchDecision::Background,
        None if autostart_due => LaunchDecision::Wait,
        _ => LaunchDecision::Launch,
    }
}

/// Numeric version of a folder like `app-1.10.2` for comparison.
fn folder_version(name: &str) -> Vec<u64> {
    name.split(|c: char| !c.is_ascii_digit())
        .filter_map(|n| n.parse().ok())
        .collect()
}

/// If `path` points inside a `WindowsApps\<Name>_<Version>_<Arch>__<Publisher>`
/// package directory, return its PackageFamilyName, package root and exe name.
pub fn msix_info(path: &str) -> Option<MsixInfo> {
    let norm = path.replace('/', "\\");
    let parts: Vec<&str> = norm.split('\\').collect();
    let wa_idx = parts
        .iter()
        .position(|s| s.eq_ignore_ascii_case("WindowsApps"))?;
    let pkg_dir = *parts.get(wa_idx + 1)?;
    let (before, publisher) = pkg_dir.split_once("__")?;
    let (pkg_name, ver) = before.split_once('_')?;
    if pkg_name.is_empty()
        || publisher.is_empty()
        || !ver.bytes().next().is_some_and(|b| b.is_ascii_digit())
    {
        return None;
    }
    let exe_name = parts.last().copied()?.trim();
    if exe_name.is_empty() || !exe_name.to_ascii_lowercase().ends_with(".exe") {
        return None;
    }
    let package_root = PathBuf::from(parts[..=wa_idx + 1].join("\\"));
    Some(MsixInfo {
        package_family_name: format!("{pkg_name}_{publisher}"),
        package_root,
        exe_name: exe_name.to_string(),
    })
}

/// Extract an `<Application Id="..." Executable="...">` id from `AppxManifest.xml`.
/// Prefers an entry whose `Executable` ends with `exe_name`. Otherwise the id is
/// only used if the package has a single application (never start a wrong one).
pub fn parse_manifest_app_id(xml: &str, exe_name: &str) -> Option<String> {
    let mut first_id: Option<String> = None;
    let mut count = 0;
    let exe_lower = exe_name.to_ascii_lowercase();
    let mut rest = xml;
    while let Some(pos) = rest.find("<Application") {
        rest = &rest[pos + "<Application".len()..];
        // Ignore `<Applications>` wrapper tag.
        if rest
            .as_bytes()
            .first()
            .is_some_and(|&b| !b.is_ascii_whitespace())
        {
            continue;
        }
        let end = rest.find('>')?;
        let tag = &rest[..end];
        rest = &rest[end + 1..];
        let Some(id) = xml_attr(tag, "Id") else {
            continue;
        };
        count += 1;
        if first_id.is_none() {
            first_id = Some(id.to_string());
        }
        if let Some(exec) = xml_attr(tag, "Executable") {
            let base = exe_file_name(exec).to_ascii_lowercase();
            if base == exe_lower {
                return Some(id.to_string());
            }
        }
    }
    first_id.filter(|_| count == 1)
}

fn xml_attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!("{name}=\"");
    let start = tag.find(&needle)? + needle.len();
    let rest = &tag[start..];
    let end = rest.find('"')?;
    let val = rest[..end].trim();
    (!val.is_empty()).then_some(val)
}

/// Resolve an executable path, falling back to the newest sibling `app-*`
/// folder if a Squirrel/Electron app updated in place.
pub fn resolve_launch_path(path: &Path) -> Option<PathBuf> {
    if path.is_file() {
        return Some(path.to_path_buf());
    }
    let file_name = path.file_name()?;
    let parent = path.parent()?;
    let parent_name = parent.file_name()?.to_str()?;
    let is_squirrel = parent_name
        .strip_prefix("app-")
        .or_else(|| parent_name.strip_prefix("APP-"))
        .is_some_and(|r| !r.is_empty() && r.bytes().next().is_some_and(|b| b.is_ascii_digit()));
    if !is_squirrel {
        return None;
    }
    let grandparent = parent.parent()?;
    let entries = std::fs::read_dir(grandparent).ok()?;
    let mut candidates: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_str()?.to_string();
            if !name.to_ascii_lowercase().starts_with("app-") {
                return None;
            }
            let exe = e.path().join(file_name);
            exe.is_file().then_some((name, exe))
        })
        .collect();
    candidates.sort_by_key(|c| folder_version(&c.0));
    candidates.pop().map(|(_, p)| p)
}

/// Resolve how to launch `raw`:
/// - For MSIX / `WindowsApps` paths (like New Outlook `olk.exe` or New Teams):
///   1. Prefer the App Execution Alias in `%LOCALAPPDATA%\Microsoft\WindowsApps\`,
///   2. Otherwise read `AppxManifest.xml` and launch via `shell:AppsFolder\<AUMID>`.
///      `find_package` returns the current install folder of a package family; it
///      is asked if the saved folder is gone because the app was updated.
/// - For regular desktop apps: use the executable directly (with Squirrel `app-*` fallback).
pub fn resolve_launch_target(
    raw: &str,
    local_app_data: Option<&Path>,
    find_package: impl Fn(&str) -> Option<PathBuf>,
) -> Option<LaunchTarget> {
    if let Some(info) = msix_info(raw) {
        if let Some(lad) = local_app_data {
            let wa = lad.join("Microsoft").join("WindowsApps");
            // The package's own folder first: another app may use the same name.
            let candidates = [
                wa.join(&info.package_family_name).join(&info.exe_name),
                wa.join(&info.exe_name),
            ];
            for alias in candidates {
                // `symlink_metadata` succeeds on Windows AppExecLink reparse points
                // where `is_file()` can return false.
                if std::fs::symlink_metadata(&alias).is_ok() {
                    return Some(LaunchTarget::Exe(alias));
                }
            }
        }
        let manifest = |root: PathBuf| std::fs::read_to_string(root.join("AppxManifest.xml")).ok();
        let xml = manifest(info.package_root)
            .or_else(|| find_package(&info.package_family_name).and_then(manifest))?;
        let app_id = parse_manifest_app_id(&xml, &info.exe_name)?;
        return Some(LaunchTarget::AppsFolder(format!(
            "{}!{app_id}",
            info.package_family_name
        )));
    }
    resolve_launch_path(Path::new(raw)).map(LaunchTarget::Exe)
}

/// Start the planned applications on a background thread, one after another.
/// Every app is checked again right before its launch, because many start
/// themselves at login and would otherwise be opened twice.
#[cfg(windows)]
pub fn launch_staggered(paths: Vec<String>) {
    use crate::{autostart, winapi};
    use crate::{log_info, log_warn};
    use std::time::Instant;

    if paths.is_empty() {
        return;
    }
    std::thread::spawn(move || {
        let delay = settle_delay(winapi::shell_age());
        log_info!("App-Start beginnt in {} s", delay.as_secs());
        std::thread::sleep(delay);
        let local_app_data = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
        let autostart: HashSet<String> = autostart::startup_exes()
            .iter()
            .map(|p| canonical_exe_key(p))
            .collect();
        // Path, the time its process was first seen without a window and
        // whether waiting for it has been logged.
        let mut queue: Vec<(String, Option<Instant>, bool)> =
            paths.into_iter().map(|p| (p, None, false)).collect();
        while !queue.is_empty() {
            let mut waiting = Vec::new();
            for (raw, seen, logged) in queue {
                let name = exe_file_name(&raw).to_string();
                let key = canonical_exe_key(&raw);
                let is_in = |v: Vec<String>| v.iter().any(|p| canonical_exe_key(p) == key);
                // Processes first: a window that appears in between is still seen.
                let since =
                    is_in(winapi::running_exes()).then(|| seen.unwrap_or_else(Instant::now));
                let has_window = is_in(winapi::windowed_exes());
                let autostart_due = autostart.contains(&key)
                    && winapi::shell_age().is_none_or(|age| age < AUTOSTART_GRACE);
                match decide_launch(
                    has_window,
                    since.map(|t| t.elapsed()),
                    reopens_window(&raw),
                    autostart_due,
                ) {
                    LaunchDecision::Skip => log_info!("App läuft bereits, kein Start: {name}"),
                    LaunchDecision::Background => {
                        log_info!("App läuft im Infobereich, kein Start: {name}")
                    }
                    LaunchDecision::Wait => {
                        if !logged {
                            log_info!("App startet selbst, warte auf sie: {name}");
                        }
                        waiting.push((raw, since, true));
                    }
                    LaunchDecision::Launch => {
                        let target = resolve_launch_target(
                            &raw,
                            local_app_data.as_deref(),
                            winapi::package_root,
                        );
                        match target {
                            Some(target) => match spawn_target(&target) {
                                Ok(_) => log_info!("App gestartet: {name}"),
                                Err(e) => {
                                    log_warn!("App konnte nicht gestartet werden ({name}): {e}")
                                }
                            },
                            None => {
                                log_warn!(
                                    "App beim Start nicht gefunden oder nicht startbar: {raw}"
                                )
                            }
                        }
                        std::thread::sleep(Duration::from_millis(800));
                    }
                }
            }
            queue = waiting;
            if !queue.is_empty() {
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    });
}

#[cfg(windows)]
fn spawn_target(target: &LaunchTarget) -> std::io::Result<std::process::Child> {
    use std::process::Command;
    match target {
        LaunchTarget::Exe(exe) => {
            let mut cmd = Command::new(exe);
            let is_alias = exe
                .to_string_lossy()
                .to_ascii_lowercase()
                .contains("\\microsoft\\windowsapps\\");
            if let Some(dir) = exe.parent().filter(|_| !is_alias) {
                cmd.current_dir(dir);
            }
            cmd.spawn()
        }
        LaunchTarget::AppsFolder(aumid) => Command::new("explorer.exe")
            .arg(format!("shell:AppsFolder\\{aumid}"))
            .spawn(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::{MonitorRef, Placement, Rect, ShowState};
    use crate::layout::Entry;
    use crate::matching::Identity;

    fn entry(exe: &str, title: &str, ignored: bool, launch: bool) -> Entry {
        Entry {
            identity: Identity {
                exe_path: exe.into(),
                class_name: "Cls".into(),
                title: title.into(),
            },
            placement: Placement {
                state: ShowState::Normal,
                restore_maximized: false,
                rect: Rect::new(0, 0, 800, 600),
                monitor: MonitorRef::default(),
            },
            ignored,
            launch,
        }
    }

    #[test]
    fn system_hosts_are_not_launchable() {
        assert!(!is_launchable_exe(r"C:\Windows\explorer.exe"));
        assert!(!is_launchable_exe(
            r"C:\Windows\System32\ApplicationFrameHost.exe"
        ));
        assert!(!is_launchable_exe(r"C:\Windows\System32\Taskmgr.exe"));
        assert!(!is_launchable_exe(r"C:\Windows\System32\mmc.exe"));
        assert!(!is_launchable_exe(r"C:\Windows\System32\rundll32.exe"));
        assert!(!is_launchable_exe(r"C:\Program Files\Java\bin\javaw.exe"));
        assert!(!is_launchable_exe(r"C:\Tools\WindowKeeper.exe"));
        assert!(!is_launchable_exe(""));
        assert!(is_launchable_exe(
            r"C:\Program Files\Mozilla Firefox\firefox.exe"
        ));
    }

    #[test]
    fn plan_deduplicates_and_respects_flags_and_running() {
        let layout = Layout {
            windows: vec![
                entry(r"C:\Apps\firefox.exe", "Tab 1", false, true),
                entry(r"C:\Apps\firefox.exe", "Tab 2", false, true),
                entry(r"C:\Apps\ignored.exe", "Ign", true, true),
                entry(r"C:\Apps\nolaunch.exe", "No", false, false),
                entry(r"C:\Windows\explorer.exe", "Files", false, true),
                entry(
                    r"C:\Users\me\AppData\Local\Discord\app-1.0.9165\Discord.exe",
                    "Discord",
                    false,
                    true,
                ),
                entry(r"C:\Apps\code.exe", "VS Code", false, true),
            ],
            ..Layout::default()
        };
        let running = vec![r"C:\Users\me\AppData\Local\Discord\app-1.0.9199\Discord.exe".into()];
        assert_eq!(
            plan_launches(&layout, &running),
            vec![r"C:\Apps\firefox.exe", r"C:\Apps\code.exe"]
        );
    }

    #[test]
    fn resolve_finds_updated_squirrel_app_folder() {
        let base = std::env::temp_dir().join(format!("wk-launch-test-{}", std::process::id()));
        let old_dir = base.join("app-1.0.1");
        let new_dir = base.join("app-1.0.2");
        std::fs::create_dir_all(&new_dir).unwrap();
        let new_exe = new_dir.join("MyApp.exe");
        std::fs::write(&new_exe, b"bin").unwrap();

        let resolved = resolve_launch_path(&old_dir.join("MyApp.exe"));
        assert_eq!(resolved, Some(new_exe));
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn newest_squirrel_folder_is_chosen_numerically() {
        let base = std::env::temp_dir().join(format!("wk-launch-num-{}", std::process::id()));
        for v in ["app-1.9.0", "app-1.10.0"] {
            std::fs::create_dir_all(base.join(v)).unwrap();
            std::fs::write(base.join(v).join("MyApp.exe"), b"bin").unwrap();
        }
        assert_eq!(
            resolve_launch_path(&base.join("app-1.8.0").join("MyApp.exe")),
            Some(base.join("app-1.10.0").join("MyApp.exe"))
        );
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn apps_that_start_themselves_are_not_launched_twice() {
        let s = Duration::from_secs;
        let decide = |window, since| decide_launch(window, since, true, false);
        assert_eq!(decide(true, None), LaunchDecision::Skip);
        assert_eq!(decide(true, Some(s(99))), LaunchDecision::Skip);
        assert_eq!(decide(false, Some(s(0))), LaunchDecision::Wait);
        assert_eq!(decide(false, Some(WINDOW_GRACE)), LaunchDecision::Launch);
        assert_eq!(decide(false, None), LaunchDecision::Launch);
    }

    #[test]
    fn tray_apps_are_not_started_again() {
        assert!(reopens_window(
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"
        ));
        assert!(!reopens_window(r"C:\Apps\TrayTool.exe"));
        let grace = Some(WINDOW_GRACE);
        assert_eq!(
            decide_launch(false, grace, false, false),
            LaunchDecision::Background
        );
        // Not running at all: started as before.
        assert_eq!(
            decide_launch(false, None, false, false),
            LaunchDecision::Launch
        );
    }

    #[test]
    fn apps_in_the_windows_autostart_are_left_to_windows() {
        assert_eq!(
            decide_launch(false, None, false, true),
            LaunchDecision::Wait
        );
        assert_eq!(decide_launch(true, None, false, true), LaunchDecision::Skip);
        assert_eq!(
            decide_launch(false, Some(WINDOW_GRACE), false, true),
            LaunchDecision::Background
        );
    }

    #[test]
    fn launches_wait_longer_right_after_login() {
        assert_eq!(settle_delay(None), LOGIN_SETTLE);
        assert_eq!(
            settle_delay(Some(Duration::from_secs(5))),
            Duration::from_secs(15)
        );
        assert_eq!(settle_delay(Some(Duration::from_secs(3600))), MIN_SETTLE);
    }

    #[test]
    fn manifest_never_picks_a_wrong_app() {
        let xml = r#"<Applications><Application Id="People" Executable="P\People.exe"></Application>
            <Application Id="Calendar" Executable="C\Calendar.exe"></Application></Applications>"#;
        assert_eq!(
            parse_manifest_app_id(xml, "Calendar.exe").as_deref(),
            Some("Calendar")
        );
        assert_eq!(parse_manifest_app_id(xml, "Files.exe"), None);
    }

    #[test]
    fn msix_info_extracts_family_and_exe() {
        let info = msix_info(
            r"C:\Program Files\WindowsApps\Microsoft.OutlookForWindows_1.2026.1201.100_x64__8wekyb3d8bbwe\olk.exe",
        )
        .unwrap();
        assert_eq!(
            info.package_family_name,
            "Microsoft.OutlookForWindows_8wekyb3d8bbwe"
        );
        assert_eq!(info.exe_name, "olk.exe");
        assert!(msix_info(r"C:\Program Files\Mozilla Firefox\firefox.exe").is_none());
    }

    #[test]
    fn msix_prefers_execution_alias_and_falls_back_to_manifest() {
        let base = std::env::temp_dir().join(format!("wk-msix-test-{}", std::process::id()));
        let lad = base.join("LocalAppData");
        let wa = lad.join("Microsoft").join("WindowsApps");
        let pkg = base
            .join("WindowsApps")
            .join("Microsoft.OutlookForWindows_1.2026.1.0_x64__8wekyb3d8bbwe");
        std::fs::create_dir_all(&wa).unwrap();
        std::fs::create_dir_all(&pkg).unwrap();
        std::fs::write(
            pkg.join("AppxManifest.xml"),
            r#"<Package><Applications><Application Id="Microsoft.OutlookforWindows" Executable="olk.exe" /></Applications></Package>"#,
        )
        .unwrap();

        let raw = pkg.join("olk.exe").to_string_lossy().to_string();
        let none = |_: &str| None;
        let by_aumid = Some(LaunchTarget::AppsFolder(
            "Microsoft.OutlookForWindows_8wekyb3d8bbwe!Microsoft.OutlookforWindows".into(),
        ));
        // Without alias -> falls back to AppsFolder AUMID from AppxManifest.xml.
        assert_eq!(resolve_launch_target(&raw, Some(&lad), none), by_aumid);

        // The app was updated since saving: ask for the current folder.
        let old = raw.replace("1.2026.1.0", "1.2025.9.0");
        assert_eq!(resolve_launch_target(&old, Some(&lad), none), None);
        assert_eq!(
            resolve_launch_target(&old, Some(&lad), |family| {
                (family == "Microsoft.OutlookForWindows_8wekyb3d8bbwe").then(|| pkg.clone())
            }),
            by_aumid
        );

        // With alias -> prefers the App Execution Alias.
        let alias = wa.join("olk.exe");
        std::fs::write(&alias, b"").unwrap();
        assert_eq!(
            resolve_launch_target(&raw, Some(&lad), none),
            Some(LaunchTarget::Exe(alias))
        );

        // The alias in the package's own folder is unambiguous and wins.
        let own_dir = wa.join("Microsoft.OutlookForWindows_8wekyb3d8bbwe");
        std::fs::create_dir_all(&own_dir).unwrap();
        std::fs::write(own_dir.join("olk.exe"), b"").unwrap();
        assert_eq!(
            resolve_launch_target(&raw, Some(&lad), none),
            Some(LaunchTarget::Exe(own_dir.join("olk.exe")))
        );

        std::fs::remove_dir_all(&base).ok();
    }
}
