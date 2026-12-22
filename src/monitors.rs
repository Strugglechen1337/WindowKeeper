//! Reacting to monitor changes: docking or only standby?
//!
//! Many monitors disconnect when they go to sleep, and Windows then moves all
//! windows to the screens that are left. That looks like undocking, but the
//! windows have to return to where they were and not to where they were saved.

use crate::geometry::{MonitorDesc, MonitorRef, Placement};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// How long a monitor may need to come back after the screens were turned on.
/// Until then it is only waited for.
const WAKE_WAIT: Duration = Duration::from_secs(8);
/// Monitors that return this long after waking up still belong to the standby.
const WAKE_PHASE: Duration = Duration::from_secs(60);

fn id(m: &MonitorDesc) -> &str {
    if m.device_id.is_empty() {
        &m.gdi_name
    } else {
        &m.device_id
    }
}

fn is_real(m: &MonitorDesc) -> bool {
    let id = m.device_id.to_lowercase();
    !id.is_empty() && !id.contains("#default_monitor#")
}

/// Identifies a set of monitors, whatever their order and resolution.
pub fn key(mons: &[MonitorDesc]) -> Vec<String> {
    let mut key: Vec<String> = mons.iter().map(|m| id(m).to_string()).collect();
    key.sort();
    key
}

/// The same monitor or one of the same model: docking stations sometimes attach
/// them to another port after standby.
fn alike(a: &MonitorDesc, b: &MonitorDesc) -> bool {
    id(a) == id(b) || MonitorRef::from_desc(a).same_model(b)
}

/// Whether every monitor of `some` has a counterpart of its own in `all`.
fn part_of(some: &[MonitorDesc], all: &[MonitorDesc]) -> bool {
    let mut free: Vec<&MonitorDesc> = all.iter().collect();
    some.iter().all(|m| {
        let found = free.iter().position(|o| alike(o, m));
        found.map(|i| free.remove(i)).is_some()
    })
}

/// The same monitors with the same resolution, scaling and arrangement.
pub fn same_arrangement(a: &[MonitorDesc], b: &[MonitorDesc]) -> bool {
    let same = |m: &MonitorDesc, o: &MonitorDesc| alike(m, o) && m.rect == o.rect && m.dpi == o.dpi;
    a.len() == b.len() && a.iter().all(|m| b.iter().any(|o| same(m, o)))
}

/// Where the windows are on the monitors in use, to put them back after standby.
#[derive(Debug, Clone, Default)]
pub struct Seen {
    pub monitors: Vec<MonitorDesc>,
    pub windows: HashMap<isize, Placement>,
}

impl Seen {
    pub fn on(monitors: Vec<MonitorDesc>) -> Seen {
        Seen {
            monitors,
            windows: HashMap::new(),
        }
    }

    /// Take over the current places. Windows that cannot be seen at the moment
    /// (in the tray, on another desktop) keep their last one.
    pub fn update(&mut self, now: Vec<(isize, Placement)>, exists: impl Fn(isize) -> bool) {
        self.windows.retain(|&w, _| exists(w));
        self.windows.extend(now);
    }
}

/// Whether someone can be working at the screens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screens {
    InUse,
    /// Turned off, also while the computer sleeps.
    Off,
    /// Turned on again this long ago.
    Woken(Duration),
}

impl Screens {
    /// The monitors of before may still come back.
    pub fn waking(self) -> bool {
        matches!(self, Screens::Woken(t) if t < WAKE_PHASE)
    }
}

/// Keeps track of [`Screens`].
#[derive(Debug, Clone, Copy, Default)]
pub struct Standby {
    off: Option<Instant>,
    woken: Option<Instant>,
}

impl Standby {
    /// The screens were turned on or off. Returns false if they already were.
    pub fn set(&mut self, on: bool, now: Instant) -> bool {
        if self.off.is_some() != on {
            return false;
        }
        (self.off, self.woken) = if on {
            (None, Some(now))
        } else {
            (Some(now), None)
        };
        true
    }

    /// Someone used the computer (last `idle` ago) after the screens went off, so
    /// they must be on: the report about that got lost.
    pub fn missed_on(&self, now: Instant, idle: Duration) -> bool {
        self.off
            .is_some_and(|t| now.duration_since(t) > idle.saturating_add(Duration::from_secs(3)))
    }

    pub fn screens(&self, now: Instant) -> Screens {
        match self.woken {
            _ if self.off.is_some() => Screens::Off,
            Some(t) if now.duration_since(t) < WAKE_PHASE => Screens::Woken(now - t),
            _ => Screens::InUse,
        }
    }
}

/// Which layout was made for the monitors in use now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Suitable {
    None,
    Active,
    Other,
}

/// What to do once the monitors have settled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// The same monitors as before: windows return to where they were.
    PutBack,
    /// Look again after this time (`None`: when the screens are turned on).
    Wait(Option<Duration>),
    /// Other monitors: choose and restore the layout for them.
    Arrange,
}

pub fn next_step(
    before: &[MonitorDesc],
    now: &[MonitorDesc],
    screens: Screens,
    suitable: Suitable,
) -> Step {
    let real = |mons: &[MonitorDesc]| mons.iter().any(is_real);
    if now.is_empty() || (suitable == Suitable::None && real(before) && !real(now)) {
        // All are gone. Windows may make up one until the next is attached.
        return Step::Wait(None);
    }
    // Monitors of the same models may also be those at home instead of at work.
    let all_there = before.len() == now.len() && part_of(now, before);
    let same = key(before) == key(now) || (all_there && suitable != Suitable::Other);
    if same && same_arrangement(before, now) {
        return Step::PutBack;
    }
    match screens {
        Screens::Off => Step::Wait(None),
        // Often the resolution is not right yet.
        Screens::Woken(_) if same => Step::PutBack,
        // With a monitor that was not there before it is certainly another place.
        Screens::Woken(t) if t < WAKE_WAIT && !all_there && part_of(now, before) => {
            Step::Wait(Some(WAKE_WAIT - t))
        }
        _ => Step::Arrange,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::{MonitorRef, Rect, ShowState};

    fn mon(id: &str, x: i32) -> MonitorDesc {
        MonitorDesc {
            device_id: id.into(),
            gdi_name: format!("D{x}"),
            adapter: "A".into(),
            rect: Rect::new(x, 0, 100, 100),
            work: Rect::new(x, 0, 100, 90),
            dpi: 96,
            primary: x == 0,
        }
    }

    const S: fn(u64) -> Duration = Duration::from_secs;

    fn next_step(before: &[MonitorDesc], now: &[MonitorDesc], screens: Screens) -> Step {
        super::next_step(before, now, screens, Suitable::None)
    }

    #[test]
    fn monitors_on_other_ports_after_standby() {
        let del = |port: &str, x| mon(&format!(r"\\?\DISPLAY#DEL1#{port}#{{e6}}"), x);
        let laptop = || mon(r"\\?\DISPLAY#LGD1#4&1#{e6}", 0);
        let before = [laptop(), del("5&UID1", 100), del("5&UID2", 200)];
        let now = [laptop(), del("5&UID7", 100), del("5&UID2", 200)];
        let woken = Screens::Woken(S(3));
        assert_eq!(next_step(&before, &now, woken), Step::PutBack);
        assert_eq!(next_step(&before, &now, Screens::InUse), Step::PutBack);
        assert!(same_arrangement(&before, &now) && key(&before) != key(&now));
        // One of two is still missing, whatever the port of the other.
        assert_eq!(next_step(&before, &now[..2], woken), Step::Wait(Some(S(5))));
        // Same models at home, with a layout of their own.
        for (now, suitable, step) in [
            (&now, Suitable::Other, Step::Arrange),
            (&now, Suitable::Active, Step::PutBack),
            (&before, Suitable::Other, Step::PutBack),
        ] {
            assert_eq!(super::next_step(&before, now, woken, suitable), step);
        }
        // Three of a kind are more than two.
        let three = [del("1", 0), del("2", 100), del("3", 200)];
        assert!(part_of(&before[1..], &three) && !part_of(&three, &before));
    }

    #[test]
    fn standby_is_not_docking() {
        let office = [mon("laptop", 0), mon("desk", 100)];
        let laptop = [mon("laptop", 0)];
        // The monitor went to sleep: nobody is looking, so wait.
        assert_eq!(next_step(&office, &laptop, Screens::Off), Step::Wait(None));
        // It needs a moment after waking up.
        assert_eq!(
            next_step(&office, &laptop, Screens::Woken(S(3))),
            Step::Wait(Some(S(5)))
        );
        // Back again, possibly in another order.
        let swapped = [mon("desk", 0), mon("laptop", 100)];
        for now in [&office, &swapped] {
            assert_eq!(next_step(&office, now, Screens::Woken(S(5))), Step::PutBack);
        }
    }

    #[test]
    fn other_monitors_are_docking() {
        let office = [mon("laptop", 0), mon("desk", 100)];
        let laptop = [mon("laptop", 0)];
        let home = [mon("laptop", 0), mon("tv", 100)];
        assert_eq!(next_step(&office, &laptop, Screens::InUse), Step::Arrange);
        assert_eq!(next_step(&laptop, &office, Screens::InUse), Step::Arrange);
        // Undocked while asleep: the monitor does not come back.
        assert_eq!(
            next_step(&office, &laptop, Screens::Woken(S(8))),
            Step::Arrange
        );
        // Opened at another place: no need to wait for the old monitors.
        assert_eq!(
            next_step(&office, &home, Screens::Woken(S(2))),
            Step::Arrange
        );
        assert_eq!(next_step(&[], &office, Screens::InUse), Step::Arrange);
    }

    #[test]
    fn without_any_monitor_there_is_nothing_to_arrange() {
        let desk = [mon(r"\\?\DISPLAY#DEL1#5&1#{e6}", 0)];
        let made_up = [mon("", 0)];
        let default = [mon(r"\\?\DISPLAY#Default_Monitor#1&2#{e6}", 0)];
        for now in [&[][..], &made_up, &default] {
            for s in [Screens::InUse, Screens::Off, Screens::Woken(S(20))] {
                assert_eq!(next_step(&desk, now, s), Step::Wait(None));
            }
        }
        assert_eq!(next_step(&desk, &desk, Screens::InUse), Step::PutBack);
        // The built-in one may look like that, too: then there is a layout for it.
        let step = super::next_step(&desk, &default, Screens::InUse, Suitable::Other);
        assert_eq!(step, Step::Arrange);
        // Virtual machines may never have a real one.
        assert_eq!(next_step(&made_up, &default, Screens::InUse), Step::Arrange);
    }

    #[test]
    fn short_glitch_and_new_resolution() {
        let office = [mon("laptop", 0), mon("desk", 100)];
        assert_eq!(next_step(&office, &office, Screens::InUse), Step::PutBack);
        let mut other = office.clone();
        other[1].rect.w = 200;
        assert_eq!(next_step(&office, &other, Screens::InUse), Step::Arrange);
        assert!(!same_arrangement(&office, &other) && key(&office) == key(&other));
        // After waking up it may still change. Nobody sees it while they are off.
        let step = |screens| next_step(&office, &other, screens);
        assert_eq!(step(Screens::Woken(S(3))), Step::PutBack);
        assert_eq!(step(Screens::Off), Step::Wait(None));
        assert_eq!(next_step(&office, &office, Screens::Off), Step::PutBack);
        // New scaling: Windows has taken care of the windows.
        let mut scaled = office.clone();
        scaled[0].dpi = 144;
        assert_eq!(next_step(&office, &scaled, Screens::InUse), Step::Arrange);
    }

    #[test]
    fn screens_after_standby() {
        let t = Instant::now();
        let mut s = Standby::default();
        // Windows reports the state right at the start: that is no waking up.
        assert!(!s.set(true, t));
        assert_eq!(s.screens(t), Screens::InUse);
        assert!(s.set(false, t) && !s.set(false, t));
        assert_eq!(s.screens(t + S(9999)), Screens::Off);
        assert!(s.set(true, t + S(10)));
        assert_eq!(s.screens(t + S(13)), Screens::Woken(S(3)));
        assert!(s.screens(t + S(13)).waking());
        assert_eq!(s.screens(t + S(70)), Screens::InUse);
        assert!(!s.missed_on(t + S(70), S(0)));
        // Used until just before they went off, and again an hour later.
        s.set(false, t);
        assert!(!s.missed_on(t + S(9), S(9)) && !s.missed_on(t + S(9), Duration::MAX));
        assert!(s.missed_on(t + S(3600), S(1)));
    }

    #[test]
    fn unseen_windows_keep_their_last_place() {
        let at = |x| Placement {
            state: ShowState::Normal,
            restore_maximized: false,
            rect: Rect::new(x, 0, 10, 10),
            monitor: MonitorRef::default(),
        };
        let mut s = Seen::on(vec![mon("laptop", 0)]);
        s.update(vec![(1, at(1)), (2, at(2)), (3, at(3))], |_| true);
        // 2 is hidden, 3 was closed.
        s.update(vec![(1, at(5))], |w| w != 3);
        assert_eq!(s.windows.len(), 2);
        assert_eq!((s.windows[&1].rect.x, s.windows[&2].rect.x), (5, 2));
    }
}
