//! All saved layouts: the active one and the others, kept in one file.

use crate::geometry::MonitorDesc;
use crate::layout::{Fit, Layout};
use serde::{Deserialize, Serialize};
use std::io;
use std::path::Path;

/// Maximum number of layouts and length of their names.
pub const MAX_LAYOUTS: usize = 10;
pub const MAX_NAME: usize = 30;

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Layouts {
    /// The layout in use. Its fields are at the top level of the file, so that
    /// files with a single layout look the same as in older versions.
    #[serde(flatten)]
    pub active: Layout,
    /// Place of the active layout in the list.
    #[serde(default)]
    pub position: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub others: Vec<Layout>,
}

impl Layouts {
    pub fn count(&self) -> usize {
        self.others.len() + 1
    }

    /// Layout number `i` of the list.
    pub fn get(&self, i: usize) -> Option<&Layout> {
        match i.cmp(&self.position) {
            std::cmp::Ordering::Less => self.others.get(i),
            std::cmp::Ordering::Equal => Some(&self.active),
            std::cmp::Ordering::Greater => self.others.get(i - 1),
        }
    }

    /// Names of all layouts in the order of the list.
    pub fn names(&self) -> Vec<String> {
        (0..self.count())
            .filter_map(|i| self.get(i))
            .map(|l| l.label().to_string())
            .collect()
    }

    pub fn index_of(&self, name: &str) -> Option<usize> {
        self.names().iter().position(|n| same_name(n, name))
    }

    /// Make layout number `i` the active one.
    pub fn switch(&mut self, i: usize) -> bool {
        if i == self.position || i >= self.count() {
            return false;
        }
        let at = if i < self.position { i } else { i - 1 };
        let next = self.others.remove(at);
        let previous = std::mem::replace(&mut self.active, next);
        let at = if self.position < i {
            self.position
        } else {
            self.position - 1
        };
        self.others.insert(at, previous);
        self.position = i;
        true
    }

    /// Add a copy of the active layout under a new name and make it active.
    pub fn add(&mut self, name: &str) -> bool {
        let Some(name) = self.usable_name(name, None) else {
            return false;
        };
        if self.count() >= MAX_LAYOUTS {
            return false;
        }
        let mut copy = self.active.clone();
        copy.name = name;
        copy.undo = None;
        let previous = std::mem::replace(&mut self.active, copy);
        self.others.insert(self.position, previous);
        self.position = self.others.len();
        true
    }

    /// Rename the active layout.
    pub fn rename(&mut self, name: &str) -> bool {
        match self.usable_name(name, Some(self.position)) {
            Some(name) => {
                self.active.name = name;
                true
            }
            None => false,
        }
    }

    /// Delete the active layout; its neighbour becomes active.
    pub fn delete_active(&mut self) -> bool {
        if self.others.is_empty() {
            return false;
        }
        self.position = self.position.min(self.others.len() - 1);
        self.active = self.others.remove(self.position);
        true
    }

    /// The trimmed name if it is not empty, too long or taken by a layout
    /// other than `except`.
    fn usable_name(&self, name: &str, except: Option<usize>) -> Option<String> {
        name_is_usable(&self.names(), name, except).then(|| name.trim().to_string())
    }

    /// The layout that suits the attached monitors best: one saved with exactly
    /// these monitors, else one whose monitors are all there. The active layout
    /// wins a tie, then the one saved last.
    pub fn best_for(&self, monitors: &[MonitorDesc]) -> Option<usize> {
        (0..self.count())
            .filter_map(|i| {
                let l = self.get(i)?;
                let fit = l.fit(monitors);
                (fit != Fit::No).then_some((fit, i == self.position, l.saved_at, i))
            })
            .max()
            .map(|(.., i)| i)
    }

    /// Forget closed windows in all layouts (Windows reuses their handles).
    pub fn retain_windows(&mut self, open: impl Fn(isize) -> bool) {
        for l in std::iter::once(&mut self.active).chain(&mut self.others) {
            l.claims.retain(|&id, _| open(id));
        }
    }

    /// Load the layouts. Same rules as for [`crate::config::Config::load`].
    pub fn load(path: &Path) -> io::Result<(Layouts, bool)> {
        let layouts = match crate::paths::read_patiently(path) {
            Ok(None) => return Ok((Layouts::default(), false)),
            Ok(Some(text)) => serde_json::from_str::<Layouts>(&text).ok(),
            Err(e) if e.kind() == io::ErrorKind::InvalidData => None,
            Err(e) => return Err(e),
        };
        Ok(match layouts {
            Some(mut l) => {
                l.position = l.position.min(l.others.len());
                (l, false)
            }
            None => {
                crate::paths::set_aside(path);
                (Layouts::default(), true)
            }
        })
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".into())
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        crate::paths::write_atomic(path, self.to_json().as_bytes())
    }
}

fn same_name(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

/// Suggestion for the name of a new layout, e.g. "2 Monitore".
pub fn free_name(names: &[String], monitors: usize) -> String {
    let base = match monitors {
        1 => "1 Monitor".to_string(),
        n => format!("{n} Monitore"),
    };
    std::iter::once(base.clone())
        .chain((2..).map(|i| format!("{base} ({i})")))
        .find(|n| name_is_usable(names, n, None))
        .unwrap_or(base)
}

/// Whether a layout may get this name (`except`: its own place in the list).
pub fn name_is_usable(names: &[String], name: &str, except: Option<usize>) -> bool {
    let name = name.trim();
    !name.is_empty()
        && name.chars().count() <= MAX_NAME
        && !name.chars().any(char::is_control)
        && !names
            .iter()
            .enumerate()
            .any(|(i, n)| Some(i) != except && same_name(n, name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::{MonitorRef, Rect};

    fn monitor(id: &str) -> MonitorDesc {
        MonitorDesc {
            device_id: format!("\\\\?\\DISPLAY#{id}#uid"),
            gdi_name: "\\\\.\\DISPLAY1".into(),
            adapter: "A".into(),
            rect: Rect::new(0, 0, 100, 100),
            work: Rect::new(0, 0, 100, 90),
            dpi: 96,
            primary: true,
        }
    }

    fn named(names: &[&str]) -> Layouts {
        let mut l = Layouts::default();
        assert!(l.rename(names[0]));
        for n in &names[1..] {
            assert!(l.add(n));
        }
        l
    }

    #[test]
    fn switching_keeps_the_order() {
        let mut l = named(&["A", "B", "C", "D"]);
        assert_eq!((l.position, l.active.label()), (3, "D"));
        for i in [0, 2, 1, 3, 1, 0, 3] {
            assert!(l.switch(i));
            assert_eq!(l.names(), ["A", "B", "C", "D"]);
            assert_eq!(l.active.label(), ["A", "B", "C", "D"][i]);
            assert_eq!(l.position, i);
        }
        assert!(!l.switch(3) && !l.switch(4));
    }

    #[test]
    fn deleting_activates_the_neighbour() {
        let mut l = named(&["A", "B", "C"]);
        assert!(l.delete_active());
        assert_eq!((l.active.label(), l.names().len()), ("B", 2));
        l.switch(0);
        assert!(l.delete_active());
        assert_eq!(l.names(), ["B"]);
        assert!(!l.delete_active());
    }

    #[test]
    fn names_are_checked() {
        let mut l = Layouts::default();
        assert_eq!(l.names(), ["Standard"]);
        assert!(!l.add(" standard ") && !l.add("  ") && !l.add(&"x".repeat(MAX_NAME + 1)));
        assert!(l.add(" Büro "));
        assert_eq!(l.names(), ["Standard", "Büro"]);
        assert!(l.rename("BÜRO") && !l.rename("Standard"));
        assert_eq!(l.index_of("büro"), Some(1));
        while l.count() < MAX_LAYOUTS {
            assert!(l.add(&format!("L{}", l.count())));
        }
        assert!(!l.add("noch eins"));
    }

    #[test]
    fn layout_is_chosen_by_monitors() {
        let refs = |ids: &[&str]| -> Vec<MonitorRef> {
            ids.iter()
                .map(|i| MonitorRef::from_desc(&monitor(i)))
                .collect()
        };
        let mut l = named(&["Büro", "Unterwegs", "Zuhause"]);
        for (i, ids) in [&["LAP#1", "DEL#1"][..], &["LAP#1"], &["LAP#1", "HP#1"]]
            .iter()
            .enumerate()
        {
            l.switch(i);
            l.active.monitors = refs(ids);
        }
        let best = |l: &Layouts, ids: &[&str]| {
            let mons: Vec<_> = ids.iter().map(|i| monitor(i)).collect();
            l.best_for(&mons)
        };
        assert_eq!(best(&l, &["DEL#1", "LAP#1"]), Some(0));
        assert_eq!(best(&l, &["LAP#1"]), Some(1));
        assert_eq!(best(&l, &["LAP#1", "HP#1"]), Some(2));
        // Same model at another dock.
        assert_eq!(best(&l, &["LAP#1", "DEL#9"]), Some(0));
        // Unknown extra monitor: the layout whose monitors are all there.
        assert_eq!(best(&l, &["LAP#1", "NEW#1"]), Some(1));
        assert_eq!(best(&l, &["NEW#1"]), None);
        assert_eq!(best(&l, &[]), None);
        // Two layouts for the same monitors: stay with the active one.
        l.active.monitors = refs(&["LAP#1"]);
        assert_eq!(best(&l, &["LAP#1"]), Some(2));
    }

    #[test]
    fn file_stays_compatible() {
        // A file written by an older version.
        let old = "{\"version\":1,\"windows\":[]}";
        let l: Layouts = serde_json::from_str(old).unwrap();
        assert_eq!(l, Layouts::default());
        // Everything is kept, and older versions still find the active layout.
        let mut l = named(&["A", "B"]);
        l.switch(0);
        let json = l.to_json();
        assert_eq!(serde_json::from_str::<Layouts>(&json).unwrap(), l);
        assert_eq!(serde_json::from_str::<Layout>(&json).unwrap(), l.active);
    }

    #[test]
    fn suggested_names_are_free() {
        let names = |n: &[&str]| n.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(free_name(&[], 1), "1 Monitor");
        assert_eq!(free_name(&names(&["Standard"]), 3), "3 Monitore");
        let taken = names(&["2 monitore", "2 Monitore (2)"]);
        assert_eq!(free_name(&taken, 2), "2 Monitore (3)");
    }

    #[test]
    fn load_repairs_the_position() {
        let dir = std::env::temp_dir().join(format!("wk-layouts-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("layout.json");
        std::fs::write(&p, "{\"version\":1,\"windows\":[],\"position\":7}").unwrap();
        assert_eq!(Layouts::load(&p).unwrap().0.position, 0);
        std::fs::write(&p, "{").unwrap();
        assert_eq!(Layouts::load(&p).unwrap(), (Layouts::default(), true));
        assert!(!p.exists() && dir.join("layout.json.bad").exists());
        assert_eq!(Layouts::load(&p).unwrap(), (Layouts::default(), false));
        let l = named(&["A", "B"]);
        l.save(&p).unwrap();
        assert_eq!(Layouts::load(&p).unwrap(), (l, false));
        std::fs::remove_dir_all(&dir).ok();
    }
}
