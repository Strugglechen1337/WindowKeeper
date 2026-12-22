//! Portable path handling: everything lives next to the executable.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// `data/` folder next to the given executable.
pub fn data_dir_for(exe: &Path) -> PathBuf {
    exe.parent().unwrap_or_else(|| Path::new(".")).join("data")
}

/// Resolve and create the data folder. If the EXE folder is not writable the
/// system temp folder is used as a last resort (never %APPDATA%). The bool is
/// true when the fallback was used.
pub fn ensure_data_dir(exe: &Path) -> (PathBuf, bool) {
    let primary = data_dir_for(exe);
    if dir_writable(&primary) {
        return (primary, false);
    }
    let fallback = std::env::temp_dir().join("WindowKeeper-data");
    let _ = std::fs::create_dir_all(&fallback);
    (fallback, true)
}

fn dir_writable(dir: &Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(".write-test");
    let ok = std::fs::write(&probe, b"x").is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

/// Write a file atomically (temp file + rename).
pub fn write_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension("tmp");
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    // Virus scanners and backup tools can lock the file for a moment. Try again
    // and never remove the old file: it is the only good copy until then.
    retry(|| std::fs::rename(&tmp, path), |_| true)
}

/// Run `f` a few times within about half a second while `again` accepts the
/// error (for files that are locked only briefly).
pub fn retry<T>(
    mut f: impl FnMut() -> io::Result<T>,
    again: impl Fn(&io::Error) -> bool,
) -> io::Result<T> {
    for _ in 0..5 {
        match f() {
            Err(e) if again(&e) => std::thread::sleep(Duration::from_millis(100)),
            r => return r,
        }
    }
    f()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_dir_is_next_to_exe() {
        assert_eq!(
            data_dir_for(Path::new("/opt/x/WindowKeeper.exe")),
            Path::new("/opt/x/data")
        );
    }

    #[test]
    fn ensure_creates_dir_and_atomic_write_works() {
        let base = std::env::temp_dir().join(format!("wk-paths-test-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let (d, fb) = ensure_data_dir(&base.join("WindowKeeper.exe"));
        assert!(!fb && d.is_dir());
        let f = d.join("a.json");
        write_atomic(&f, b"1").unwrap();
        write_atomic(&f, b"22").unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"22");
        // A failed write leaves the old content alone.
        let dir = d.join("b.json");
        std::fs::create_dir_all(dir.join("x")).unwrap();
        assert!(write_atomic(&dir, b"3").is_err());
        assert!(dir.join("x").is_dir());
        std::fs::remove_dir_all(&base).ok();
    }
}
