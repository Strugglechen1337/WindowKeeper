//! Window identity and matching of saved entries against live windows.

use serde::{Deserialize, Serialize};

/// Stable identity of a window: executable path + class name (+ title).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub exe_path: String,
    pub class_name: String,
    #[serde(default)]
    pub title: String,
}

/// Window classes shared by many unrelated windows; the title decides there.
const GENERIC_CLASSES: &[&str] = &[
    "",
    "#32770",
    "ApplicationFrameWindow",
    "Window",
    "MainWindow",
    "SunAwtFrame",
    "TkTopLevel",
];

pub fn is_generic_class(class: &str) -> bool {
    GENERIC_CLASSES
        .iter()
        .any(|g| g.eq_ignore_ascii_case(class))
}

/// Normalize an executable path for matching across case, slashes and
/// versioned app folders (e.g. Squirrel `app-1.0.9165` or `WindowsApps` MSIX).
pub fn canonical_exe_key(p: &str) -> String {
    let lower = p.replace('/', "\\").to_lowercase();
    let parts: Vec<&str> = lower.split('\\').collect();
    let mut out: Vec<String> = Vec::with_capacity(parts.len());
    for (i, &seg) in parts.iter().enumerate() {
        let prev = i.checked_sub(1).and_then(|j| parts.get(j)).copied();
        if let Some(rest) = seg.strip_prefix("app-") {
            if !rest.is_empty()
                && rest.bytes().next().is_some_and(|b| b.is_ascii_digit())
                && rest.bytes().all(|b| b.is_ascii_digit() || b == b'.')
            {
                out.push("app-*".into());
                continue;
            }
        }
        if prev == Some("windowsapps") {
            if let Some((before, publisher)) = seg.split_once("__") {
                if let Some((pkg, ver)) = before.split_once('_') {
                    if !pkg.is_empty() && ver.bytes().next().is_some_and(|b| b.is_ascii_digit()) {
                        out.push(format!("{pkg}__{publisher}"));
                        continue;
                    }
                }
            }
        }
        out.push(seg.into());
    }
    out.join("\\")
}

/// Normalize a title for comparison (case, whitespace, "modified" markers).
pub fn norm_title(t: &str) -> String {
    t.trim()
        .trim_start_matches(['*', '•', '●', ' '])
        .trim()
        .to_lowercase()
}

fn similarity(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let prefix = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let suffix = a
        .iter()
        .rev()
        .zip(b.iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    prefix + suffix.min(a.len().min(b.len()) - prefix)
}

/// Normalize a window class. WPF appends a GUID that is new on every start
/// (`HwndWrapper[App.exe;;<guid>]`), so that part must not take part.
pub fn canonical_class(class: &str) -> String {
    let lower = class.to_lowercase();
    if lower.starts_with("hwndwrapper[") {
        if let Some((head, _guid)) = lower.rsplit_once(';') {
            return head.to_string();
        }
    }
    lower
}

/// Application and window class; windows with the same key can stand in for
/// each other. Compare keys instead of recomputing them for every pair.
pub fn group_key(id: &Identity) -> (String, String) {
    (
        canonical_exe_key(&id.exe_path),
        canonical_class(&id.class_name),
    )
}

/// What is already known about the saved entry a live window belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Claim {
    /// New window, may take any free entry.
    Free,
    /// Recently assigned; its title may still change while the app loads, so
    /// a clearly better entry may replace the current one.
    Soft(usize),
    /// Finally assigned (or finally without an entry): never changes and
    /// blocks its entry for other windows.
    Settled(Option<usize>),
    /// Holds this entry but cannot be seen right now (in the tray, on another
    /// desktop). Only a window that fits better may take the entry over.
    Hidden(usize),
}

/// A soft claim is only given up for an entry that fits better than this.
const SOFT_CLAIM_BONUS: usize = 8;

/// For every live window return the index of the saved identity it matches.
///
/// Rules: executable + class must agree. Within such a group an exact
/// (normalized) title match wins. For non generic classes the remaining
/// windows are paired by best title similarity, then by order. For generic
/// classes only title matches count. Every saved entry is used at most once.
pub fn match_windows(saved: &[Identity], live: &[Identity]) -> Vec<Option<usize>> {
    match_windows_claimed(saved, live, &vec![Claim::Free; live.len()])
}

/// [`match_windows`] that respects existing assignments (`claims[i]` belongs
/// to `live[i]`). Hidden windows have to come last.
pub fn match_windows_claimed(
    saved: &[Identity],
    live: &[Identity],
    claims: &[Claim],
) -> Vec<Option<usize>> {
    // Candidate pairs: (tier, score, live index, saved index).
    let mut pairs: Vec<(u8, usize, usize, usize)> = Vec::new();
    let saved_keys: Vec<_> = saved.iter().map(group_key).collect();
    for (li, l) in live.iter().enumerate() {
        let claim = claims.get(li).copied().unwrap_or(Claim::Free);
        if let Claim::Settled(entry) = claim {
            if let Some(si) = entry.filter(|&si| si < saved.len()) {
                pairs.push((3, 0, li, si));
            }
            continue;
        }
        let lt = norm_title(&l.title);
        let key = group_key(l);
        for (si, s) in saved.iter().enumerate() {
            if saved_keys[si] != key {
                continue;
            }
            let st = norm_title(&s.title);
            let hidden = claim == Claim::Hidden(si);
            if matches!(claim, Claim::Hidden(_)) && !hidden {
                continue;
            }
            let mine = hidden || claim == Claim::Soft(si);
            let bonus = if mine { SOFT_CLAIM_BONUS } else { 0 };
            if st == lt {
                // With the same title the window that can be seen wins.
                pairs.push((2, if hidden { 0 } else { bonus }, li, si));
            } else if mine || !is_generic_class(&l.class_name) {
                pairs.push((1, similarity(&lt, &st) + bonus, li, si));
            }
        }
    }
    // Best pairs first; ties keep the order of the windows and entries.
    pairs.sort_by(|a, b| {
        (b.0, b.1)
            .cmp(&(a.0, a.1))
            .then((a.2, a.3).cmp(&(b.2, b.3)))
    });

    let mut result: Vec<Option<usize>> = vec![None; live.len()];
    let mut used = vec![false; saved.len()];
    for (_, _, li, si) in pairs {
        if result[li].is_none() && !used[si] {
            used[si] = true;
            result[li] = Some(si);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(exe: &str, class: &str, title: &str) -> Identity {
        Identity {
            exe_path: exe.into(),
            class_name: class.into(),
            title: title.into(),
        }
    }

    #[test]
    fn single_window_matches_despite_title_change() {
        let saved = [id("C:\\a\\app.exe", "AppWnd", "Doc1 - App")];
        let live = [id("c:/a/APP.exe", "appwnd", "Doc2 - App")];
        assert_eq!(match_windows(&saved, &live), vec![Some(0)]);
    }

    #[test]
    fn different_exe_or_class_never_match() {
        let saved = [id("C:\\a.exe", "X", "t")];
        assert_eq!(
            match_windows(&saved, &[id("C:\\b.exe", "X", "t")]),
            vec![None]
        );
        assert_eq!(
            match_windows(&saved, &[id("C:\\a.exe", "Y", "t")]),
            vec![None]
        );
    }

    #[test]
    fn exact_titles_win_over_order() {
        let saved = [
            id("e.exe", "Cls", "One"),
            id("e.exe", "Cls", "Two"),
            id("e.exe", "Cls", "Three"),
        ];
        let live = [id("e.exe", "Cls", "Three"), id("e.exe", "Cls", "One")];
        assert_eq!(match_windows(&saved, &live), vec![Some(2), Some(0)]);
    }

    #[test]
    fn similarity_picks_closest_title() {
        let saved = [
            id("e.exe", "Cls", "Notes - Editor"),
            id("e.exe", "Cls", "Report.txt - Editor"),
        ];
        let live = [id("e.exe", "Cls", "Report2.txt - Editor")];
        assert_eq!(match_windows(&saved, &live), vec![Some(1)]);
    }

    #[test]
    fn generic_class_requires_title() {
        let saved = [id("host.exe", "ApplicationFrameWindow", "Rechner")];
        let live = [
            id("host.exe", "ApplicationFrameWindow", "Einstellungen"),
            id("host.exe", "ApplicationFrameWindow", "Rechner"),
        ];
        assert_eq!(match_windows(&saved, &live), vec![None, Some(0)]);
    }

    #[test]
    fn saved_entries_are_used_once() {
        let saved = [id("e.exe", "Cls", "A")];
        let live = [id("e.exe", "Cls", "A"), id("e.exe", "Cls", "B")];
        assert_eq!(match_windows(&saved, &live), vec![Some(0), None]);
    }

    #[test]
    fn modified_marker_is_ignored() {
        assert_eq!(norm_title("*Untitled "), norm_title("untitled"));
    }

    #[test]
    fn versioned_app_paths_match_after_update() {
        let saved = [
            id(
                r"C:\Users\me\AppData\Local\Discord\app-1.0.9165\Discord.exe",
                "Chrome_WidgetWin_1",
                "Discord",
            ),
            id(
                r"C:\Program Files\WindowsApps\MSTeams_24295.605.3225.8804_x64__8wekyb3d8bbwe\ms-teams.exe",
                "TeamsWebView",
                "Chat | Microsoft Teams",
            ),
        ];
        let live = [
            id(
                r"C:\Users\me\AppData\Local\Discord\app-1.0.9199\Discord.exe",
                "Chrome_WidgetWin_1",
                "Discord",
            ),
            id(
                r"C:\Program Files\WindowsApps\MSTeams_25001.1.2.3_x64__8wekyb3d8bbwe\ms-teams.exe",
                "TeamsWebView",
                "Kalender | Microsoft Teams",
            ),
        ];
        assert_eq!(match_windows(&saved, &live), vec![Some(0), Some(1)]);
    }

    const OLK: &str = r"C:\Program Files\WindowsApps\Microsoft.OutlookForWindows_1.2_arm64__8wekyb3d8bbwe\olk.exe";

    fn outlook(title: &str) -> Identity {
        id(OLK, "Outlook Host", title)
    }

    #[test]
    fn outlook_main_window_wins_its_entry_back_from_the_splash() {
        let saved = [
            outlook("Projektrunde – Besprechung – Kalender"),
            outlook("Posteingang – Muster, Max – Outlook"),
        ];
        // The splash holds the inbox entry, the main window got the meeting.
        let splash = outlook("Outlook");
        let live = [splash, outlook("Kalender – Muster, Max – Outlook")];
        let claims = [Claim::Soft(1), Claim::Soft(0)];
        assert_eq!(
            match_windows_claimed(&saved, &live, &claims),
            vec![Some(0), Some(1)]
        );
        // Splash gone: the main window moves over to its own entry.
        assert_eq!(
            match_windows_claimed(&saved, &live[1..], &claims[1..]),
            vec![Some(1)]
        );
    }

    #[test]
    fn best_fitting_window_gets_the_entry_regardless_of_order() {
        let saved = [outlook("Posteingang – Muster, Max – Outlook")];
        let live = [
            outlook("Projektrunde – Besprechung"),
            outlook("Kalender – Muster, Max – Outlook"),
        ];
        assert_eq!(match_windows(&saved, &live), vec![None, Some(0)]);
    }

    #[test]
    fn settled_window_keeps_its_entry_when_a_second_one_opens() {
        let saved = [id("e.exe", "Cls", "Start - Browser")];
        // The new window is on top (first) and even has the saved title.
        let live = [
            id("e.exe", "Cls", "Start - Browser"),
            id("e.exe", "Cls", "News - Browser"),
        ];
        assert_eq!(
            match_windows_claimed(&saved, &live, &[Claim::Free, Claim::Settled(Some(0))]),
            vec![None, Some(0)]
        );
        // A settled window without an entry never takes one.
        assert_eq!(
            match_windows_claimed(&saved, &live, &[Claim::Settled(None), Claim::Free]),
            vec![None, Some(0)]
        );
    }

    #[test]
    fn other_windows_do_not_take_the_entry_of_a_hidden_one() {
        let teams = |t: &str| id("ms-teams.exe", "TeamsWebView", t);
        let saved = [teams("Chat | Microsoft Teams")];
        let plan = |new: &str, hidden: &str| {
            let live = [teams(new), teams(hidden)];
            match_windows_claimed(&saved, &live, &[Claim::Free, Claim::Hidden(0)])[0]
        };
        // The main window is in the tray, a meeting opens.
        assert_eq!(
            plan("Meeting | Microsoft Teams", "Chat | Microsoft Teams"),
            None
        );
        assert_eq!(
            plan("Meeting | Microsoft Teams", "Kalender | Microsoft Teams"),
            None
        );
        // The app made a new main window and only hid the old one or a splash.
        assert_eq!(
            plan("Chat | Microsoft Teams", "Chat | Microsoft Teams"),
            Some(0)
        );
        assert_eq!(plan("Chat | Microsoft Teams (2)", "Teams"), Some(0));
        // A hidden window blocks nothing but its own entry.
        let saved = [teams("A"), teams("B")];
        assert_eq!(
            match_windows_claimed(
                &saved,
                &[teams("C"), teams("B")],
                &[Claim::Free, Claim::Hidden(0)]
            ),
            vec![Some(1), Some(0)]
        );
    }

    #[test]
    fn small_title_changes_do_not_move_a_soft_claim() {
        let saved = [id("e.exe", "Cls", "abc"), id("e.exe", "Cls", "abd")];
        let live = [id("e.exe", "Cls", "abdx")];
        assert_eq!(
            match_windows_claimed(&saved, &live, &[Claim::Soft(0)]),
            vec![Some(0)]
        );
    }

    #[test]
    fn wpf_class_guid_is_ignored() {
        let saved = [id(
            "h.exe",
            "HwndWrapper[Client.UI;;a2ec3c6e-e8bc]",
            "Client",
        )];
        let live = [id(
            "h.exe",
            "HwndWrapper[Client.UI;;4cf106a7-0d51]",
            "Client",
        )];
        assert_eq!(match_windows(&saved, &live), vec![Some(0)]);
        assert_ne!(
            canonical_class("HwndWrapper[A;;1]"),
            canonical_class("HwndWrapper[B;;1]")
        );
    }
}
