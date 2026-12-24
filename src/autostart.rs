//! Autostart via HKCU\...\Run (the only registry key this app writes) and the
//! list of other programs Windows starts at login (only read).

use std::path::Path;

pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
pub const VALUE_NAME: &str = "WindowKeeper";

/// Registry command line for the given EXE (always quoted).
pub fn command_for(exe: &Path) -> String {
    format!("\"{}\"", exe.display())
}

/// True if the stored command points to `exe` (quotes/case/slashes ignored).
pub fn points_to(stored: &str, exe: &Path) -> bool {
    fn norm(s: &str) -> String {
        s.trim().trim_matches('"').replace('/', "\\").to_lowercase()
    }
    norm(stored) == norm(&exe.display().to_string())
}

/// Program of a `Run` command line, without quotes and arguments.
pub fn command_exe(command: &str) -> Option<&str> {
    let c = command.trim();
    if let Some(rest) = c.strip_prefix('"') {
        return rest.split('"').next().filter(|p| !p.is_empty());
    }
    let end = c.to_ascii_lowercase().find(".exe")? + ".exe".len();
    Some(&c[..end])
}

/// Task Manager stores in the first byte whether an autostart entry is active
/// (even) or switched off (odd). No data: never touched, active.
pub fn is_approved(data: &[u8]) -> bool {
    data.first().is_none_or(|b| b % 2 == 0)
}

#[cfg(windows)]
pub use imp::*;

#[cfg(windows)]
mod imp {
    use super::*;
    use windows::core::{w, PCWSTR, PWSTR};
    use windows::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS};
    use windows::Win32::System::Registry::{
        RegCloseKey, RegDeleteValueW, RegEnumValueW, RegOpenKeyExW, RegQueryValueExW,
        RegSetValueExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE,
        REG_SAM_FLAGS, REG_SZ,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn open(access: REG_SAM_FLAGS) -> Option<HKEY> {
        open_key(HKEY_CURRENT_USER, RUN_KEY, access)
    }

    fn open_key(root: HKEY, path: &str, access: REG_SAM_FLAGS) -> Option<HKEY> {
        let mut key = HKEY::default();
        let path = wide(path);
        let rc = unsafe { RegOpenKeyExW(root, PCWSTR(path.as_ptr()), 0, access, &mut key) };
        (rc == ERROR_SUCCESS).then_some(key)
    }

    /// Names and raw data of all values of a key; empty if it does not exist.
    fn values(root: HKEY, path: &str) -> Vec<(String, Vec<u8>)> {
        let mut out = Vec::new();
        let Some(key) = open_key(root, path, KEY_READ) else {
            return out;
        };
        // Registry limit for value names, so only the data can be too long.
        let mut name = vec![0u16; 16_384];
        let mut data = vec![0u8; 8192];
        for i in 0.. {
            let mut name_len = name.len() as u32;
            let mut len = data.len() as u32;
            let rc = unsafe {
                RegEnumValueW(
                    key,
                    i,
                    PWSTR(name.as_mut_ptr()),
                    &mut name_len,
                    None,
                    None,
                    Some(data.as_mut_ptr()),
                    Some(&mut len),
                )
            };
            if rc == ERROR_MORE_DATA {
                continue;
            }
            if rc != ERROR_SUCCESS {
                break;
            }
            out.push((
                String::from_utf16_lossy(&name[..name_len as usize]),
                data[..len as usize].to_vec(),
            ));
        }
        unsafe {
            let _ = RegCloseKey(key);
        }
        out
    }

    /// Programs Windows starts at login through the `Run` keys, without the
    /// entries switched off in Task Manager.
    pub fn startup_exes() -> Vec<String> {
        const RUN_KEY_32: &str = r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Run";
        const APPROVED: &str =
            r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved";
        let mut out = Vec::new();
        for (root, run, approved) in [
            (HKEY_CURRENT_USER, RUN_KEY, "Run"),
            (HKEY_LOCAL_MACHINE, RUN_KEY, "Run"),
            (HKEY_LOCAL_MACHINE, RUN_KEY_32, "Run32"),
        ] {
            let states = values(root, &format!(r"{APPROVED}\{approved}"));
            for (name, data) in values(root, run) {
                let off = states
                    .iter()
                    .any(|(n, state)| n.eq_ignore_ascii_case(&name) && !is_approved(state));
                let text: Vec<u16> = data
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|b| u16::from_le_bytes(*b))
                    .take_while(|&c| c != 0)
                    .collect();
                if !off {
                    out.extend(command_exe(&String::from_utf16_lossy(&text)).map(String::from));
                }
            }
        }
        out
    }

    /// Currently stored autostart command, if any.
    pub fn read() -> Option<String> {
        let key = open(KEY_READ)?;
        let mut buf = vec![0u16; 2048];
        let mut size = (buf.len() * 2) as u32;
        let rc = unsafe {
            RegQueryValueExW(
                key,
                w!("WindowKeeper"),
                None,
                None,
                Some(buf.as_mut_ptr() as *mut u8),
                Some(&mut size),
            )
        };
        unsafe {
            let _ = RegCloseKey(key);
        }
        if rc != ERROR_SUCCESS {
            return None;
        }
        let len = (size as usize / 2).min(buf.len());
        let s = String::from_utf16_lossy(&buf[..len]);
        Some(s.trim_end_matches('\0').to_string())
    }

    pub fn is_enabled() -> bool {
        read().is_some()
    }

    /// Enable (write current EXE path) or disable (remove value) autostart.
    pub fn set(enabled: bool, exe: &Path) -> Result<(), String> {
        let key = open(KEY_WRITE).ok_or("Registry-Schlüssel konnte nicht geöffnet werden")?;
        let rc = if enabled {
            let data: Vec<u16> = wide(&command_for(exe));
            let bytes =
                unsafe { std::slice::from_raw_parts(data.as_ptr() as *const u8, data.len() * 2) };
            unsafe { RegSetValueExW(key, w!("WindowKeeper"), 0, REG_SZ, Some(bytes)) }
        } else {
            let r = unsafe { RegDeleteValueW(key, w!("WindowKeeper")) };
            // A missing value is fine when disabling.
            if r.0 == 2 {
                ERROR_SUCCESS
            } else {
                r
            }
        };
        unsafe {
            let _ = RegCloseKey(key);
        }
        if rc == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(format!("Registry-Fehler {}", rc.0))
        }
    }

    /// If autostart is on but points elsewhere (EXE moved), rewrite it.
    pub fn refresh_path(exe: &Path) -> bool {
        match read() {
            Some(stored) if !points_to(&stored, exe) => set(true, exe).is_ok(),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_and_comparison() {
        let p = Path::new(r"C:\Program Files\WK\WindowKeeper.exe");
        assert_eq!(command_for(p), r#""C:\Program Files\WK\WindowKeeper.exe""#);
        assert!(points_to(&command_for(p), p));
        assert!(points_to(r"c:\program files\wk\windowkeeper.exe", p));
        assert!(!points_to(r#""D:\WindowKeeper.exe""#, p));
    }

    #[test]
    fn program_of_a_run_command() {
        assert_eq!(
            command_exe(r#""C:\Program Files\App\App.exe" --tray"#),
            Some(r"C:\Program Files\App\App.exe")
        );
        assert_eq!(
            command_exe(r"C:\Program Files\App\App.EXE /background"),
            Some(r"C:\Program Files\App\App.EXE")
        );
        assert_eq!(command_exe(""), None);
        assert_eq!(command_exe("\""), None);
    }

    #[test]
    fn entries_switched_off_in_task_manager() {
        assert!(is_approved(&[]));
        assert!(is_approved(&[2, 0, 0]));
        assert!(is_approved(&[6, 0, 0]));
        assert!(!is_approved(&[3, 0, 0]));
    }
}
