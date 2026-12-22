//! One saved layout: window placements, the merge logic, undo and clean-up.

use crate::geometry::{MonitorDesc, MonitorRef, Placement};
use crate::matching::{
    canonical_exe_key, group_key, match_windows, match_windows_claimed, Claim, Identity,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

fn default_true() -> bool {
    true
}

/// Maximum number of saved entries per exe+class group.
pub const MAX_PER_GROUP: usize = 12;
/// Maximum total number of saved entries.
pub const MAX_TOTAL: usize = 400;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub identity: Identity,
    pub placement: Placement,
    /// Ignored entries stay in the list but are never updated by saving and
    /// never restored automatically (only via the per-entry button).
    #[serde(default)]
    pub ignored: bool,
    /// Start this app when WindowKeeper starts (if `launch_on_start` is on).
    #[serde(default = "default_true")]
    pub launch: bool,
}

/// Points to one saved entry. Two windows can have the same identity (e.g. two
/// Explorer windows of one folder), so the position is needed as well.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryRef {
    pub index: usize,
    pub identity: Identity,
}

/// Saved entry a window was assigned to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Assigned {
    pub entry: usize,
    /// Known for sure, because the entry was saved from this very window.
    pub certain: bool,
}

/// An open window that holds an entry but cannot be seen right now: it is in the
/// tray, on another desktop or does not respond.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hidden {
    pub id: isize,
    pub entry: usize,
    pub identity: Identity,
}

/// What was done to a layout (and can be undone).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Change {
    Save,
    CleanUp,
    Delete,
}

/// The state before the last change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Undo {
    pub change: Change,
    /// The change was undone already: this state brings it back.
    #[serde(default)]
    pub redo: bool,
    pub saved_at: u64,
    pub monitors: Vec<MonitorRef>,
    pub windows: Vec<Entry>,
}

/// How well a layout suits the attached monitors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Fit {
    /// At least one of its monitors is missing.
    No,
    /// All its monitors are there, but others as well.
    Partly,
    /// Same monitor models, but connected differently (other dock or port).
    SameModels,
    Exact,
}

/// Entries without an open window.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Unused {
    /// The app has other windows open, so this one is really gone.
    pub gone: Vec<EntryRef>,
    /// The app is not open at all.
    pub closed: Vec<EntryRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Layout {
    pub version: u32,
    /// Empty for the first layout until the user names it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// Unix seconds of the last save (0 = unknown, e.g. from an old version).
    #[serde(default)]
    pub saved_at: u64,
    /// Monitors attached at the last save (empty in files of old versions).
    #[serde(default)]
    pub monitors: Vec<MonitorRef>,
    #[serde(default)]
    pub windows: Vec<Entry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo: Option<Undo>,
    /// Entry each open window (by handle) was assigned to.
    #[serde(skip)]
    pub claims: HashMap<isize, Assigned>,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            version: 1,
            name: String::new(),
            saved_at: 0,
            monitors: Vec::new(),
            windows: Vec::new(),
            undo: None,
            claims: HashMap::new(),
        }
    }
}

impl Layout {
    /// Name shown to the user.
    pub fn label(&self) -> &str {
        if self.name.is_empty() {
            "Standard"
        } else {
            &self.name
        }
    }

    pub fn is_empty(&self) -> bool {
        self.windows.is_empty()
    }

    pub fn identities(&self) -> Vec<Identity> {
        self.windows.iter().map(|e| e.identity.clone()).collect()
    }

    pub fn ignored_count(&self) -> usize {
        self.windows.iter().filter(|e| e.ignored).count()
    }

    /// Index of the entry with exactly this identity.
    pub fn position_of(&self, identity: &Identity) -> Option<usize> {
        self.windows.iter().position(|e| &e.identity == identity)
    }

    /// Index of the referenced entry, also if the list changed in between.
    pub fn find(&self, r: &EntryRef) -> Option<usize> {
        match self.windows.get(r.index) {
            Some(e) if e.identity == r.identity => Some(r.index),
            _ => self.position_of(&r.identity),
        }
    }

    /// Turn launching on or off for an application. All its entries share the
    /// setting: the app is started once, no matter how many windows it had.
    pub fn set_launch(&mut self, idx: usize, launch: bool) {
        let Some(key) = self.exe_key(idx) else {
            return;
        };
        for e in &mut self.windows {
            if canonical_exe_key(&e.identity.exe_path) == key {
                e.launch = launch;
            }
        }
    }

    fn exe_key(&self, idx: usize) -> Option<String> {
        self.windows
            .get(idx)
            .map(|e| canonical_exe_key(&e.identity.exe_path))
    }

    /// Launch setting for a new window of an already known application.
    fn inherited_launch(&self, exe_path: &str) -> bool {
        let key = canonical_exe_key(exe_path);
        let mut known = self
            .windows
            .iter()
            .filter(|e| !e.ignored && canonical_exe_key(&e.identity.exe_path) == key)
            .peekable();
        known.peek().is_none() || known.any(|e| e.launch)
    }

    /// For every live window the saved entry to restore it to. Ignored
    /// entries take part in the matching (so a live window is not paired with
    /// a different entry) but are never returned.
    pub fn restore_plan(&self, live: &[Identity]) -> Vec<Option<usize>> {
        self.restore_plan_claimed(live, &vec![Claim::Free; live.len()], &[])
    }

    /// [`Self::restore_plan`] that respects existing assignments.
    pub fn restore_plan_claimed(
        &self,
        live: &[Identity],
        claims: &[Claim],
        hidden: &[Hidden],
    ) -> Vec<Option<usize>> {
        self.owners(live, claims, hidden)
            .into_iter()
            .take(live.len())
            .map(|m| m.filter(|&si| !self.windows[si].ignored))
            .collect()
    }

    /// Entry of every live window, followed by those of the hidden ones.
    fn owners(&self, live: &[Identity], claims: &[Claim], hidden: &[Hidden]) -> Vec<Option<usize>> {
        let ids: Vec<Identity> = live
            .iter()
            .chain(hidden.iter().map(|h| &h.identity))
            .cloned()
            .collect();
        let claims: Vec<Claim> = claims
            .iter()
            .copied()
            .chain(hidden.iter().map(|h| Claim::Hidden(h.entry)))
            .collect();
        match_windows_claimed(&self.identities(), &ids, &claims)
    }

    /// Windows that hold an entry but are not among the `shown` ones. `identify`
    /// returns `None` for windows that no longer exist.
    pub fn hidden(
        &self,
        shown: &[isize],
        identify: impl Fn(isize) -> Option<Identity>,
    ) -> Vec<Hidden> {
        let mut out: Vec<Hidden> = self
            .claims
            .iter()
            .filter(|(id, _)| !shown.contains(id))
            .filter_map(|(&id, a)| {
                let saved = &self.windows.get(a.entry)?.identity;
                let now = identify(id)?;
                // Saved from this very window: it fits, whatever its title is now.
                // The program is compared because Windows reuses handles.
                let fits = a.certain && saved.exe_path.eq_ignore_ascii_case(&now.exe_path);
                Some(Hidden {
                    id,
                    entry: a.entry,
                    identity: if fits { saved.clone() } else { now },
                })
            })
            .collect();
        out.sort_by_key(|h| h.id);
        out
    }

    /// Whether a live window belongs to an ignored entry.
    pub fn is_ignored(&self, live: &[Identity], claims: &[Claim], hidden: &[Hidden]) -> Vec<bool> {
        self.owners(live, claims, hidden)
            .into_iter()
            .take(live.len())
            .map(|m| m.is_some_and(|si| self.windows[si].ignored))
            .collect()
    }

    /// Index (into `live`) of the window that belongs to saved entry `idx`,
    /// regardless of the ignore flag. Used for the per-entry restore.
    pub fn live_index_for(&self, idx: usize, live: &[Identity]) -> Option<usize> {
        match_windows(&self.identities(), live)
            .iter()
            .position(|m| *m == Some(idx))
    }

    /// Merge a snapshot of live windows into the saved layout.
    ///
    /// Matched entries are updated in place, unmatched live windows are
    /// appended, saved entries without a live counterpart are kept (their
    /// application may simply be closed). Ignored entries are left untouched
    /// (and their live window is not added a second time). Returns true if
    /// anything changed.
    pub fn merge(&mut self, live: Vec<Entry>) -> bool {
        let before = self.windows.clone();
        let claims = vec![Claim::Free; live.len()];
        self.merge_claimed(live, &claims, &[]);
        self.windows != before
    }

    /// [`Self::merge`] that respects existing assignments. Returns the entry
    /// every live window belongs to now, followed by those of the hidden ones.
    pub fn merge_claimed(
        &mut self,
        live: Vec<Entry>,
        claims: &[Claim],
        hidden: &[Hidden],
    ) -> Vec<Option<usize>> {
        let ids: Vec<Identity> = live.iter().map(|e| e.identity.clone()).collect();
        let mut matches = self.owners(&ids, claims, hidden).into_iter();
        let mut owner = Vec::with_capacity(ids.len() + hidden.len());
        for (entry, m) in live.into_iter().zip(matches.by_ref()) {
            let idx = m.unwrap_or(self.windows.len());
            match self.windows.get_mut(idx) {
                Some(e) if e.ignored => {}
                Some(e) => {
                    e.identity = entry.identity;
                    e.placement = entry.placement;
                }
                None => {
                    let launch = entry.launch && self.inherited_launch(&entry.identity.exe_path);
                    self.windows.push(Entry { launch, ..entry });
                }
            }
            owner.push(Some(idx));
        }
        owner.extend(matches);
        let open: Vec<usize> = owner.iter().copied().flatten().collect();
        let kept = self.trim(&open);
        owner
            .into_iter()
            .map(|i| i.and_then(|i| kept.iter().position(|&k| k == i)))
            .collect()
    }

    /// Enforce the per-group and total caps. Drops the oldest entries first,
    /// but ignored entries and those of open windows (`live`) only if there is
    /// no other choice. Returns the previous indices of the remaining entries.
    fn trim(&mut self, live: &[usize]) -> Vec<usize> {
        let n = self.windows.len();
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by_key(|&i| {
            let ignored = self.windows[i].ignored;
            (ignored || live.contains(&i), ignored, i)
        });
        let mut groups: HashMap<(String, String), usize> = HashMap::new();
        let keys: Vec<_> = self
            .windows
            .iter()
            .map(|e| group_key(&e.identity))
            .collect();
        for k in &keys {
            *groups.entry(k.clone()).or_default() += 1;
        }
        let mut drop = vec![false; n];
        for &i in &order {
            if let Some(count) = groups.get_mut(&keys[i]).filter(|c| **c > MAX_PER_GROUP) {
                *count -= 1;
                drop[i] = true;
            }
        }
        let excess = drop
            .iter()
            .filter(|d| !**d)
            .count()
            .saturating_sub(MAX_TOTAL);
        let rest: Vec<usize> = order
            .into_iter()
            .filter(|&i| !drop[i])
            .take(excess)
            .collect();
        for i in rest {
            drop[i] = true;
        }
        let mut i = 0;
        self.windows.retain(|_| {
            i += 1;
            !drop[i - 1]
        });
        (0..n).filter(|&i| !drop[i]).collect()
    }

    /// Take over the open windows (`ids` are their handles) as the new state.
    /// The entries of `hidden` windows stay as they are.
    pub fn capture(
        &mut self,
        ids: &[isize],
        live: Vec<Entry>,
        hidden: &[Hidden],
        monitors: &[MonitorDesc],
        now: u64,
    ) {
        let before = self.state(Change::Save);
        let known = self.known_claims(ids);
        let owners = self.merge_claimed(live, &known, hidden);
        let was_certain = |id| self.claims.get(&id).is_some_and(|a| a.certain);
        self.claims = ids
            .iter()
            .map(|&id| (id, true))
            .chain(hidden.iter().map(|h| (h.id, was_certain(h.id))))
            .zip(owners)
            .filter_map(|((id, certain), entry)| {
                entry.map(|entry| (id, Assigned { entry, certain }))
            })
            .collect();
        self.monitors = monitors.iter().map(MonitorRef::from_desc).collect();
        self.saved_at = now;
        if !before.windows.is_empty() && before.windows != self.windows {
            self.undo = Some(before);
        }
    }

    /// What is known about open windows when the user saves or restores: only
    /// assignments from the last save are certain, all others may be corrected.
    pub fn known_claims(&self, ids: &[isize]) -> Vec<Claim> {
        ids.iter()
            .map(|id| match self.claims.get(id) {
                Some(a) if a.certain => Claim::Settled(Some(a.entry)),
                Some(a) => Claim::Soft(a.entry),
                None => Claim::Free,
            })
            .collect()
    }

    fn state(&self, change: Change) -> Undo {
        Undo {
            change,
            redo: false,
            saved_at: self.saved_at,
            monitors: self.monitors.clone(),
            windows: self.windows.clone(),
        }
    }

    /// Remove entries; assignments to later entries move up.
    pub fn remove(&mut self, gone: &[usize], change: Change) {
        if gone.is_empty() {
            return;
        }
        let before = self.state(change);
        let mut i = 0;
        self.windows.retain(|_| {
            i += 1;
            !gone.contains(&(i - 1))
        });
        self.claims.retain(|_, a| {
            let keep = !gone.contains(&a.entry);
            a.entry -= gone.iter().filter(|&&g| g < a.entry).count();
            keep
        });
        self.undo = Some(before);
    }

    /// Go back to the state before the last change. Calling it again brings the
    /// change back.
    pub fn undo(&mut self) -> bool {
        let Some(mut u) = self.undo.take() else {
            return false;
        };
        std::mem::swap(&mut self.windows, &mut u.windows);
        std::mem::swap(&mut self.monitors, &mut u.monitors);
        std::mem::swap(&mut self.saved_at, &mut u.saved_at);
        let moved = moved_entries(&u.windows, &self.windows, u.change);
        self.claims.retain(|_, a| {
            a.certain = false;
            let new = moved.get(a.entry).copied().flatten();
            a.entry = new.unwrap_or_default();
            new.is_some()
        });
        u.redo = !u.redo;
        self.undo = Some(u);
        true
    }

    /// Entries whose windows are not open. `open` are the handles of all open
    /// windows, `live` the identities of those among them that can be read, and
    /// `unclear` the programs with windows that cannot be read at the moment
    /// (busy, on another virtual desktop): their entries are never listed.
    pub fn unused(
        &self,
        ids: &[isize],
        live: &[Identity],
        open: impl Fn(isize) -> bool,
        unclear: &[String],
    ) -> Unused {
        let mut used: Vec<bool> = self.windows.iter().map(|e| e.ignored).collect();
        let found = match_windows_claimed(&self.identities(), live, &self.known_claims(ids));
        let claimed = self.claims.iter().filter(|(&id, _)| open(id));
        for i in found
            .into_iter()
            .flatten()
            .chain(claimed.map(|(_, a)| a.entry))
        {
            if let Some(u) = used.get_mut(i) {
                *u = true;
            }
        }
        let keys = |paths: &mut dyn Iterator<Item = &String>| -> Vec<String> {
            paths.map(|p| canonical_exe_key(p)).collect()
        };
        let running = keys(&mut live.iter().map(|l| &l.exe_path));
        let unclear = keys(&mut unclear.iter());
        let mut out = Unused::default();
        for (index, e) in self.windows.iter().enumerate().filter(|(i, _)| !used[*i]) {
            let key = canonical_exe_key(&e.identity.exe_path);
            let r = EntryRef {
                index,
                identity: e.identity.clone(),
            };
            if unclear.contains(&key) {
                continue;
            } else if running.contains(&key) {
                out.gone.push(r);
            } else {
                out.closed.push(r);
            }
        }
        out
    }

    /// Monitors this layout was saved with. Files of old versions do not have
    /// them, so take those of the saved windows.
    fn saved_monitors(&self) -> Vec<&MonitorRef> {
        if !self.monitors.is_empty() {
            return self.monitors.iter().collect();
        }
        let mut out: Vec<&MonitorRef> = Vec::new();
        for e in self.windows.iter().filter(|e| !e.ignored) {
            let m = &e.placement.monitor;
            let known =
                |o: &&MonitorRef| (&o.device_id, &o.gdi_name) == (&m.device_id, &m.gdi_name);
            if !out.iter().any(known) {
                out.push(m);
            }
        }
        out
    }

    /// Whether this is the layout for the attached monitors, so that saving may
    /// replace it. Otherwise it belongs to another place.
    pub fn is_for(&self, monitors: &[MonitorDesc]) -> bool {
        let fit = self.fit(monitors);
        // Old files only know the monitors that had windows on them.
        self.is_empty() || fit >= Fit::SameModels || (self.monitors.is_empty() && fit != Fit::No)
    }

    /// How well this layout suits the attached monitors.
    pub fn fit(&self, monitors: &[MonitorDesc]) -> Fit {
        let mut missing = self.saved_monitors();
        let mut free: Vec<&MonitorDesc> = monitors.iter().collect();
        if missing.is_empty() {
            return Fit::No;
        }
        // Every saved monitor needs one of its own.
        let mut pair = |same: fn(&MonitorRef, &MonitorDesc) -> bool| {
            missing.retain(|s| match free.iter().position(|m| same(s, m)) {
                Some(i) => {
                    free.remove(i);
                    false
                }
                None => true,
            });
            missing.is_empty()
        };
        let exact = pair(MonitorRef::matches);
        let found = exact || pair(MonitorRef::same_model);
        match (found, free.is_empty(), exact) {
            (false, ..) => Fit::No,
            (true, false, _) => Fit::Partly,
            (true, true, false) => Fit::SameModels,
            (true, true, true) => Fit::Exact,
        }
    }
}

/// New index of every entry in `was` after going to `now` by undoing (or
/// redoing) a change.
fn moved_entries(was: &[Entry], now: &[Entry], change: Change) -> Vec<Option<usize>> {
    if change == Change::Save {
        // Saving updates titles and appends, but leaves entries where they are.
        return was
            .iter()
            .enumerate()
            .map(|(i, e)| {
                now.get(i)
                    .filter(|n| group_key(&n.identity) == group_key(&e.identity))
                    .map(|_| i)
            })
            .collect();
    }
    // Otherwise entries were only taken out (or put back in) somewhere.
    let same = |a: &Entry, b: &Entry| a.identity == b.identity;
    let mut out = vec![None; was.len()];
    let (mut i, mut j) = (0, 0);
    while i < was.len() && j < now.len() {
        if same(&was[i], &now[j]) {
            out[i] = Some(j);
            (i, j) = (i + 1, j + 1);
        } else if was.len() > now.len() {
            i += 1;
        } else {
            j += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::{MonitorRef, Rect, ShowState};

    fn entry(title: &str, x: i32) -> Entry {
        Entry {
            identity: Identity {
                exe_path: "C:\\e.exe".into(),
                class_name: "Cls".into(),
                title: title.into(),
            },
            placement: Placement {
                state: ShowState::Normal,
                restore_maximized: false,
                rect: Rect::new(x, 0, 100, 100),
                monitor: MonitorRef::default(),
            },
            ignored: false,
            launch: true,
        }
    }

    #[test]
    fn merge_updates_adds_and_keeps() {
        let mut l = Layout::default();
        assert!(l.merge(vec![entry("A", 1), entry("B", 2)]));
        assert_eq!(l.windows.len(), 2);
        // A moved, B closed (not in snapshot): B is kept.
        assert!(l.merge(vec![entry("A", 10)]));
        assert_eq!(l.windows.len(), 2);
        assert_eq!(l.windows[0].placement.rect.x, 10);
        assert_eq!(l.windows[1].identity.title, "B");
        // A new window of another class is appended.
        let mut other = entry("C", 3);
        other.identity.class_name = "Other".into();
        assert!(l.merge(vec![entry("A", 10), other.clone()]));
        assert_eq!(l.windows.len(), 3);
        // Same snapshot again: nothing changes.
        assert!(!l.merge(vec![entry("A", 10), other]));
    }

    #[test]
    fn group_cap_drops_oldest() {
        let mut l = Layout::default();
        for i in 0..(MAX_PER_GROUP + 5) {
            // Distinct titles with no similarity so each is a new entry.
            let t = format!("{}{}", char::from(b'a' + (i % 26) as u8), "#".repeat(i));
            l.windows.push(entry(&t, i as i32));
        }
        l.trim(&[]);
        assert_eq!(l.windows.len(), MAX_PER_GROUP);
        assert_eq!(l.windows[0].placement.rect.x, 5);
    }

    #[test]
    fn open_windows_survive_the_cap() {
        let mut l = Layout::default();
        for i in 0..(MAX_PER_GROUP + 2) {
            l.windows.push(entry(&"#".repeat(i + 1), i as i32));
        }
        // The oldest entry belongs to an open window.
        assert_eq!(l.trim(&[0])[..2], [0, 3]);
        assert_eq!(l.windows.len(), MAX_PER_GROUP);
        assert_eq!(l.windows[0].placement.rect.x, 0);
        assert_eq!(l.windows[1].placement.rect.x, 3);
    }

    #[test]
    fn total_cap_is_enforced() {
        let mut l = Layout::default();
        for i in 0..(MAX_TOTAL + 3) {
            let mut e = entry("T", i as i32);
            e.identity.exe_path = format!("C:\\{i}.exe");
            l.windows.push(e);
        }
        l.trim(&[]);
        assert_eq!(l.windows.len(), MAX_TOTAL);
        assert_eq!(l.windows[0].placement.rect.x, 3);
    }

    #[test]
    fn same_identity_twice_is_told_apart() {
        let mut l = Layout::default();
        l.merge(vec![entry("Same", 1), entry("Same", 2)]);
        let r = |index| EntryRef {
            index,
            identity: entry("Same", 0).identity,
        };
        assert_eq!(l.find(&r(1)), Some(1));
        l.windows.remove(0);
        // The list changed in between: fall back to the identity.
        assert_eq!(l.find(&r(1)), Some(0));
    }

    #[test]
    fn saving_keeps_known_windows_apart_after_title_changes() {
        let mut l = Layout::default();
        l.merge(vec![entry("Alpha", 1), entry("Beta", 2)]);
        l.windows[0].ignored = true;
        // Both windows changed their titles; by title alone they would swap.
        let live = vec![entry("Beta", 10), entry("Alpha", 20)];
        let claims = [Claim::Settled(Some(0)), Claim::Settled(Some(1))];
        assert_eq!(l.merge_claimed(live, &claims, &[]), vec![Some(0), Some(1)]);
        assert_eq!(l.windows[0].placement.rect.x, 1);
        assert_eq!(l.windows[1].placement.rect.x, 20);
    }

    #[test]
    fn launch_setting_belongs_to_the_app() {
        let mut l = Layout::default();
        let mut other = entry("O", 3);
        other.identity.exe_path = "C:\\other.exe".into();
        l.merge(vec![entry("A", 1), entry("B", 2), other]);
        l.set_launch(1, false);
        let flags: Vec<bool> = l.windows.iter().map(|e| e.launch).collect();
        assert_eq!(flags, [false, false, true]);
        // One more window of the same app does not turn it on again.
        l.merge(vec![entry("A", 1), entry("B", 2), entry("C", 4)]);
        assert!(!l.windows[3].launch);
    }

    fn titles(l: &Layout) -> Vec<&str> {
        l.windows.iter().map(|e| &*e.identity.title).collect()
    }

    fn claim(l: &Layout, id: isize) -> Option<(usize, bool)> {
        l.claims.get(&id).map(|a| (a.entry, a.certain))
    }

    #[test]
    fn saving_can_be_undone_and_redone() {
        let mut l = Layout::default();
        l.capture(&[10, 11], vec![entry("A", 1), entry("B", 2)], &[], &[], 100);
        assert!(l.undo.is_none(), "nothing to go back to");
        // Same windows with new titles and places, swapped order.
        l.capture(&[11, 10], vec![entry("A", 5), entry("B", 6)], &[], &[], 200);
        assert_eq!(titles(&l), ["B", "A"]);
        assert_eq!(claim(&l, 11), Some((1, true)));
        let saved = l.windows.clone();
        assert!(l.undo());
        assert_eq!((titles(&l), l.saved_at), (vec!["A", "B"], 100));
        assert_eq!(claim(&l, 11), Some((1, false)));
        assert!(l.undo.as_ref().unwrap().redo);
        assert!(l.undo());
        assert_eq!((&l.windows, l.saved_at), (&saved, 200));
        assert!(!l.undo.as_ref().unwrap().redo);
        // Saving the same state again keeps the way back.
        let undo = l.undo.clone();
        l.capture(&[11, 10], vec![entry("A", 5), entry("B", 6)], &[], &[], 300);
        assert_eq!(l.undo, undo);
        assert!(!Layout::default().undo());
    }

    #[test]
    fn undo_follows_windows_with_new_titles() {
        let mut l = Layout::default();
        l.capture(&[10, 11], vec![entry("A", 1), entry("B", 2)], &[], &[], 1);
        l.capture(&[10, 11], vec![entry("New", 1), entry("B", 2)], &[], &[], 2);
        l.undo();
        assert_eq!(claim(&l, 10), Some((0, false)));
        assert_eq!(claim(&l, 11), Some((1, false)));
    }

    #[test]
    fn removing_moves_assignments_and_can_be_undone() {
        let mut l = Layout::default();
        let live = ["A", "B", "C", "B"].map(|t| entry(t, 0)).to_vec();
        l.capture(&[1, 2, 3, 4], live, &[], &[], 1);
        l.remove(&[2, 0], Change::CleanUp);
        assert_eq!(titles(&l), ["B", "B"]);
        assert_eq!(claim(&l, 2), Some((0, true)));
        assert_eq!(claim(&l, 4), Some((1, true)));
        assert_eq!((claim(&l, 1), claim(&l, 3)), (None, None));
        assert_eq!(l.undo.as_ref().unwrap().change, Change::CleanUp);
        l.undo();
        assert_eq!(titles(&l), ["A", "B", "C", "B"]);
        assert_eq!(claim(&l, 2), Some((1, false)));
        assert_eq!(claim(&l, 4), Some((3, false)));
        l.undo();
        assert_eq!(titles(&l), ["B", "B"]);
        assert_eq!(claim(&l, 2), Some((0, false)));
        assert_eq!(claim(&l, 4), Some((1, false)));
        let undo = l.undo.clone();
        l.remove(&[], Change::Delete);
        assert_eq!(l.undo, undo);
    }

    #[test]
    fn unused_entries_are_found() {
        let app = |exe: &str, title: &str| {
            let mut e = entry(title, 0);
            e.identity.exe_path = format!("C:\\{exe}.exe");
            e
        };
        let mut l = Layout::default();
        let all = vec![
            app("web", "One"),
            app("web", "Two"),
            app("web", "Ignored"),
            app("web", "Other desktop"),
            app("mail", "Inbox"),
            app("busy", "Busy"),
        ];
        l.capture(&[1, 2, 3, 4, 5, 6], all, &[], &[], 1);
        l.windows[2].ignored = true;
        // Window 2 and the mail app were closed; 4 and 6 cannot be read.
        let open = |id| [1, 4, 6].contains(&id);
        let live = [app("web", "One").identity];
        let refs = |v: &[EntryRef]| v.iter().map(|r| r.index).collect::<Vec<_>>();
        let u = l.unused(&[1], &live, open, &[]);
        assert_eq!((refs(&u.gone), refs(&u.closed)), (vec![1], vec![4]));
        // Without assignments a program with unreadable windows is left out.
        l.claims.clear();
        let u = l.unused(&[1], &live, |id| id == 1, &["c:\\WEB.exe".into()]);
        assert_eq!((refs(&u.gone), refs(&u.closed)), (vec![], vec![4, 5]));
    }

    #[test]
    fn fit_of_old_layouts_uses_the_monitors_of_the_windows() {
        let mon = |n: u32| MonitorDesc {
            device_id: String::new(),
            gdi_name: format!("\\\\.\\DISPLAY{n}"),
            adapter: "A".into(),
            rect: Rect::new(0, 0, 10, 10),
            work: Rect::new(0, 0, 10, 10),
            dpi: 96,
            primary: true,
        };
        let mut l = Layout::default();
        assert_eq!(l.fit(&[mon(1)]), Fit::No);
        for n in [1, 2, 2] {
            let mut e = entry("T", 0);
            e.placement.monitor = MonitorRef::from_desc(&mon(n));
            l.windows.push(e);
        }
        assert_eq!(l.fit(&[mon(1), mon(2)]), Fit::Exact);
        assert_eq!(l.fit(&[mon(1), mon(2), mon(3)]), Fit::Partly);
        assert_eq!(l.fit(&[mon(1)]), Fit::No);
        l.monitors = vec![MonitorRef::from_desc(&mon(1))];
        assert_eq!(l.fit(&[mon(1)]), Fit::Exact);
    }

    #[test]
    fn old_layout_without_ignored_flag_still_loads() {
        let json = r#"{"version":1,"windows":[{"identity":{"exe_path":"C:\\e.exe",
            "class_name":"Cls","title":"T"},"placement":{"state":"normal",
            "restore_maximized":false,"rect":{"x":1,"y":2,"w":3,"h":4},
            "monitor":{"dpi":96,"work":{"x":0,"y":0,"w":10,"h":10}}}}]}"#;
        let l: Layout = serde_json::from_str(json).unwrap();
        assert_eq!(l.windows.len(), 1);
        assert!(!l.windows[0].ignored);
        assert!(l.windows[0].launch);
    }

    #[test]
    fn merge_keeps_ignored_entries_untouched() {
        let mut l = Layout::default();
        l.merge(vec![entry("A", 1), entry("B", 2)]);
        l.windows[0].ignored = true;
        // A moved: the ignored entry keeps its old position and flag and the
        // live window is not appended as a duplicate.
        assert!(!l.merge(vec![entry("A", 99), entry("B", 2)]));
        assert_eq!(l.windows.len(), 2);
        assert!(l.windows[0].ignored);
        assert_eq!(l.windows[0].placement.rect.x, 1);
        // Non-ignored entries are still updated and never become ignored.
        assert!(l.merge(vec![entry("B", 5)]));
        assert_eq!(l.windows[1].placement.rect.x, 5);
        assert!(!l.windows[1].ignored);
        assert_eq!(l.ignored_count(), 1);
    }

    #[test]
    fn restore_plan_skips_ignored_but_per_entry_lookup_does_not() {
        let mut l = Layout::default();
        l.merge(vec![entry("A", 1), entry("B", 2)]);
        l.windows[0].ignored = true;
        let live = vec![entry("B", 0).identity, entry("A", 0).identity];
        assert_eq!(l.restore_plan(&live), vec![Some(1), None]);
        assert_eq!(l.live_index_for(0, &live), Some(1));
        assert_eq!(l.live_index_for(1, &live), Some(0));
        assert_eq!(l.live_index_for(0, &live[..1]), None);
    }

    #[test]
    fn trim_prefers_dropping_non_ignored() {
        let mut l = Layout::default();
        for i in 0..(MAX_PER_GROUP + 1) {
            let t = format!("{}{}", char::from(b'a' + (i % 26) as u8), "#".repeat(i));
            l.windows.push(entry(&t, i as i32));
        }
        l.windows[0].ignored = true;
        l.trim(&[]);
        assert_eq!(l.windows.len(), MAX_PER_GROUP);
        assert!(l.windows[0].ignored);
        assert_eq!(l.windows[1].placement.rect.x, 2);
    }

    #[test]
    fn position_lookup_by_identity() {
        let mut l = Layout::default();
        l.merge(vec![entry("A", 1), entry("B", 2)]);
        assert_eq!(l.position_of(&entry("B", 0).identity), Some(1));
        assert_eq!(l.position_of(&entry("Z", 0).identity), None);
    }

    fn desk_monitor(model: &str, port: &str) -> MonitorDesc {
        MonitorDesc {
            device_id: format!("\\\\?\\DISPLAY#{model}#{port}"),
            gdi_name: format!("{model}{port}"),
            adapter: "A".into(),
            rect: Rect::new(0, 0, 100, 100),
            work: Rect::new(0, 0, 100, 90),
            dpi: 96,
            primary: true,
        }
    }

    fn hidden(l: &Layout, shown: &[isize], titles: &[(isize, &str)]) -> Vec<Hidden> {
        l.hidden(shown, |id| {
            let (_, title) = titles.iter().find(|(w, _)| *w == id)?;
            Some(entry(title, 0).identity)
        })
    }

    #[test]
    fn hidden_window_keeps_its_entry_when_another_one_opens() {
        let mut l = Layout::default();
        l.capture(&[1], vec![entry("Chat", 1)], &[], &[], 1);
        // Closed to the tray, then a meeting opens.
        let h = hidden(&l, &[2], &[(1, "Chat")]);
        assert_eq!((h.len(), h[0].entry), (1, 0));
        let meeting = [entry("Meeting", 0).identity];
        let plan = |h: &[Hidden]| l.restore_plan_claimed(&meeting, &[Claim::Free], h);
        assert_eq!(plan(&h), vec![None]);
        // Really closed: the entry is free again.
        assert_eq!(plan(&hidden(&l, &[2], &[])), vec![Some(0)]);
        // The same goes if another program got the handle.
        let other = Identity {
            exe_path: "other.exe".into(),
            ..entry("Chat", 1).identity
        };
        assert_eq!(
            plan(&l.hidden(&[2], |_| Some(other.clone()))),
            vec![Some(0)]
        );
        // A new title does not matter.
        assert_eq!(plan(&hidden(&l, &[2], &[(1, "Calls")])), vec![None]);
    }

    #[test]
    fn saving_leaves_the_entries_of_hidden_windows_alone() {
        let mut l = Layout::default();
        let two = vec![entry("Chat", 1), entry("Notes", 2)];
        l.capture(&[1, 2], two, &[], &[], 1);
        let h = hidden(&l, &[2, 3], &[(1, "Chat")]);
        let now = vec![entry("Notes", 20), entry("Meeting", 30)];
        l.capture(&[2, 3], now, &h, &[], 2);
        let saved: Vec<_> = l
            .windows
            .iter()
            .map(|e| (e.identity.title.as_str(), e.placement.rect.x))
            .collect();
        assert_eq!(saved, vec![("Chat", 1), ("Notes", 20), ("Meeting", 30)]);
        // Still assigned, so it is neither unused nor given away later.
        assert_eq!(l.claims[&1].entry, 0);
        assert_eq!((l.claims[&2].entry, l.claims[&3].entry), (1, 2));
        let live = [entry("Notes", 0).identity, entry("Meeting", 0).identity];
        assert_eq!(l.unused(&[2, 3], &live, |_| true, &[]), Unused::default());
    }

    #[test]
    fn ignored_windows_are_recognized() {
        let mut l = Layout::default();
        l.capture(&[1, 2], vec![entry("A", 1), entry("B", 2)], &[], &[], 1);
        l.windows[1].ignored = true;
        let live = [entry("B", 0).identity, entry("A", 0).identity];
        let claims = l.known_claims(&[2, 1]);
        assert_eq!(l.is_ignored(&live, &claims, &[]), vec![true, false]);
    }

    #[test]
    fn saving_may_only_replace_the_layout_of_these_monitors() {
        let (a, b) = (desk_monitor("AAA", "1"), desk_monitor("BBB", "1"));
        let mut l = Layout::default();
        assert!(l.is_for(std::slice::from_ref(&a)));
        l.capture(&[1], vec![entry("A", 1)], &[], &[a.clone(), b.clone()], 1);
        assert!(l.is_for(&[a.clone(), b.clone()]));
        // Undocked, with one more, and at a desk of the same kind.
        assert!(!l.is_for(std::slice::from_ref(&a)));
        assert!(!l.is_for(&[a.clone(), b.clone(), desk_monitor("CCC", "1")]));
        assert!(l.is_for(&[a.clone(), desk_monitor("BBB", "2")]));
        // Old files only know the monitors of the windows.
        l.monitors.clear();
        l.windows[0].placement.monitor = MonitorRef::from_desc(&a);
        assert!(l.is_for(&[a, b.clone()]) && !l.is_for(&[b]));
    }
}
