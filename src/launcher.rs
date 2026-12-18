//! Startup app launching: plans which saved applications should be started
//! (pure, testable) and spawns them staggered on Windows, including MSIX /
//! Microsoft Store apps (such as New Outlook `olk.exe` or New Teams).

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
/// Prefers an entry whose `Executable` ends with `exe_name`, otherwise falls back
/// to the first `<Application Id="...">`.
pub fn parse_manifest_app_id(xml: &str, exe_name: &str) -> Option<String> {
    let mut first_id: Option<String> = None;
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
    first_id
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
    candidates.sort_by(|a, b| a.0.cmp(&b.0));
    candidates.pop().map(|(_, p)| p)
}

/// Resolve how to launch `raw`:
/// - For MSIX / `WindowsApps` paths (like New Outlook `olk.exe` or New Teams):
///   1. Prefer the App Execution Alias in `%LOCALAPPDATA%\Microsoft\WindowsApps\`,
///   2. Otherwise read `AppxManifest.xml` and launch via `shell:AppsFolder\<AUMID>`.
/// - For regular desktop apps: use the executable directly (with Squirrel `app-*` fallback).
pub fn resolve_launch_target(raw: &str, local_app_data: Option<&Path>) -> Option<LaunchTarget> {
    if let Some(info) = msix_info(raw) {
        if let Some(lad) = local_app_data {
            let wa = lad.join("Microsoft").join("WindowsApps");
            let candidates = [
                wa.join(&info.exe_name),
                wa.join(&info.package_family_name).join(&info.exe_name),
            ];
            for alias in candidates {
                // `symlink_metadata` succeeds on Windows AppExecLink reparse points
                // where `is_file()` can return false.
                if std::fs::symlink_metadata(&alias).is_ok() {
                    return Some(LaunchTarget::Exe(alias));
                }
            }
        }
        let manifest_path = info.package_root.join("AppxManifest.xml");
        if let Ok(xml) = std::fs::read_to_string(&manifest_path) {
            if let Some(app_id) = parse_manifest_app_id(&xml, &info.exe_name) {
                return Some(LaunchTarget::AppsFolder(format!(
                    "{}!{app_id}",
                    info.package_family_name
                )));
            }
        }
        return None;
    }
    resolve_launch_path(Path::new(raw)).map(LaunchTarget::Exe)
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
        let local_app_data = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
        for raw in paths {
            let name = exe_file_name(&raw).to_string();
            let Some(target) = resolve_launch_target(&raw, local_app_data.as_deref()) else {
                log_warn!("App beim Start nicht gefunden oder nicht startbar: {raw}");
                continue;
            };
            let res = match &target {
                LaunchTarget::Exe(resolved) => {
                    let mut cmd = Command::new(resolved);
                    let is_alias = resolved
                        .to_string_lossy()
                        .to_ascii_lowercase()
                        .contains("\\microsoft\\windowsapps\\");
                    if !is_alias {
                        if let Some(dir) = resolved.parent() {
                            cmd.current_dir(dir);
                        }
                    }
                    cmd.spawn()
                }
                LaunchTarget::AppsFolder(aumid) => Command::new("explorer.exe")
                    .arg(format!("shell:AppsFolder\\{aumid}"))
                    .spawn(),
            };
            match res {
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
        // Without alias -> falls back to AppsFolder AUMID from AppxManifest.xml.
        assert_eq!(
            resolve_launch_target(&raw, Some(&lad)),
            Some(LaunchTarget::AppsFolder(
                "Microsoft.OutlookForWindows_8wekyb3d8bbwe!Microsoft.OutlookforWindows".into()
            ))
        );

        // With alias -> prefers the App Execution Alias.
        let alias = wa.join("olk.exe");
        std::fs::write(&alias, b"").unwrap();
        assert_eq!(
            resolve_launch_target(&raw, Some(&lad)),
            Some(LaunchTarget::Exe(alias))
        );

        std::fs::remove_dir_all(&base).ok();
    }
}
