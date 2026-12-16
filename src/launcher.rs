//! Startup app launching: plans which saved applications should be started
//! (pure, testable) and spawns them staggered on Windows.

use crate::layout::Layout;
use crate::matching::canonical_exe_key;
use crate::ui_model::exe_file_name;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// System/shell hosts that should never be launched directly as standalone apps.
const NON_LAUNCHABLE: &[&str] = &[
    "applicationframehost.exe",
    "explorer.exe",
    "shellexperiencehost.exe",
    "searchhost.exe",
    "startmenuexperiencehost.exe",
    "lockapp.exe",
    "textinputhost.exe",
    "windowkeeper.exe",
    "windowkeeper-arm64.exe",
];

/// True if this executable can be safely launched directly by WindowKeeper.
pub fn is_launchable_exe(path: &str) -> bool {
    let name = exe_file_name(path).trim();
    if name.is_empty() {
        return false;
    }
    !NON_LAUNCHABLE.iter().any(|&n| n.eq_ignore_ascii_case(name))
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
    candidates.sort_by(|a, b| a.0.cmp(&b.0));
    candidates.pop().map(|(_, p)| p)
}

/// Spawn planned applications on a background thread with a small stagger so
/// Windows startup stays responsive.
#[cfg(windows)]
pub fn launch_staggered(paths: Vec<String>) {
    if paths.is_empty() {
        return;
    }
    use crate::{log_info, log_warn};
    use std::process::Command;
    use std::time::Duration;

    std::thread::spawn(move || {
        // Give the desktop/shell a short moment right after login.
        std::thread::sleep(Duration::from_secs(2));
        for raw in paths {
            let name = exe_file_name(&raw).to_string();
            let Some(resolved) = resolve_launch_path(Path::new(&raw)) else {
                log_warn!("App beim Start nicht gefunden: {raw}");
                continue;
            };
            let mut cmd = Command::new(&resolved);
            if let Some(dir) = resolved.parent() {
                cmd.current_dir(dir);
            }
            match cmd.spawn() {
                Ok(_) => log_info!("App gestartet: {name}"),
                Err(e) => log_warn!("App konnte nicht gestartet werden ({name}): {e}"),
            }
            std::thread::sleep(Duration::from_millis(800));
        }
    });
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
        assert!(!is_launchable_exe(r"C:\Tools\WindowKeeper.exe"));
        assert!(!is_launchable_exe(""));
        assert!(is_launchable_exe(
            r"C:\Program Files\Mozilla Firefox\firefox.exe"
        ));
    }

    #[test]
    fn plan_deduplicates_and_respects_flags_and_running() {
        let layout = Layout {
            version: 1,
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
}
