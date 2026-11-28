//! Which processes `detach {close: true}` may end: only what winseatd itself started with
//! `launch`. Pure decisions over pids, creation times and the snapshot taken before the spawn,
//! so they can be tested without starting anything.
//!
//! A pid alone never counts (Windows and macOS reuse pids): every decision also needs the
//! process's creation time, read from the live process right before acting.

use std::collections::{BTreeMap, BTreeSet};

/// What `launch` saw: the started process, the pids alive before it, and the processes of the
/// launched tree seen while waiting for the window (the attached one included).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchRecord {
    /// The pid `launch` started.
    pub root: u32,
    /// Its creation time (Windows: 100 ns since 1601; macOS: µs since 1970). Descendants must
    /// be created at or after it. `u64::MAX` when unknown: then only `known` entries count.
    pub root_created: u64,
    /// Pids alive just before the spawn: never ours.
    pub before: BTreeSet<u32>,
    /// pid → creation time of the processes of the launched tree seen at launch time.
    pub known: BTreeMap<u32, u64>,
}

impl LaunchRecord {
    pub fn new(root: u32, root_created: Option<u64>, before: BTreeSet<u32>) -> LaunchRecord {
        let root_created = root_created.unwrap_or(u64::MAX);
        let mut known = BTreeMap::new();
        if root_created != u64::MAX {
            known.insert(root, root_created);
        }
        LaunchRecord { root, root_created, before, known }
    }

    /// Remember a process of the launched tree (only if it passes [`LaunchRecord::is_ours`]).
    #[cfg(any(windows, test))]
    pub fn remember(&mut self, pid: u32, created: Option<u64>) {
        if let Some(c) = created.filter(|c| self.is_ours(pid, Some(*c))) {
            self.known.insert(pid, c);
        }
    }

    /// May `pid`, created at `created` (None = cannot be read), be ended as part of this launch?
    ///
    /// * creation time unknown → no;
    /// * the launched pid → only with its recorded creation time;
    /// * a pid that existed before the launch → never;
    /// * a process recorded at launch → only with the recorded creation time (pid reuse);
    /// * any other → only if created at or after the launched process.
    pub fn is_ours(&self, pid: u32, created: Option<u64>) -> bool {
        let Some(c) = created else { return false };
        if pid == 0 {
            return false;
        }
        if pid == self.root {
            return self.root_created != u64::MAX && c == self.root_created;
        }
        if self.before.contains(&pid) {
            return false;
        }
        if let Some(&k) = self.known.get(&pid) {
            return c == k;
        }
        self.root_created != u64::MAX && c >= self.root_created
    }

    /// The launched tree alive now: the recorded processes that are still the same process,
    /// plus their descendants (from the current `(pid, parent)` pairs) that pass `is_ours` and
    /// were created no earlier than their parent. pid → creation time.
    #[cfg(any(windows, test))]
    pub fn alive_tree(&self, pairs: &[(u32, u32)], created: impl Fn(u32) -> Option<u64>) -> BTreeMap<u32, u64> {
        let mut out: BTreeMap<u32, u64> = BTreeMap::new();
        for &pid in self.known.keys() {
            let c = created(pid);
            if self.is_ours(pid, c) {
                out.insert(pid, c.expect("is_ours needs a creation time"));
            }
        }
        // Walk down from what we have; bounded (pid reuse can make cycles).
        for _ in 0..pairs.len().max(1) {
            let mut added = false;
            for &(pid, parent) in pairs {
                if out.contains_key(&pid) {
                    continue;
                }
                let Some(&pc) = out.get(&parent) else { continue };
                let c = created(pid);
                if self.is_ours(pid, c) && c.is_some_and(|c| c >= pc) {
                    out.insert(pid, c.expect("checked"));
                    added = true;
                }
            }
            if !added {
                break;
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec() -> LaunchRecord {
        // Launched pid 100 at t=1000; pids 4, 50, 300 existed before.
        let mut r = LaunchRecord::new(100, Some(1000), [4, 50, 300].into_iter().collect());
        r.remember(200, Some(1005));
        r
    }

    #[test]
    fn ours_decision() {
        let r = rec();
        // The launched pid: only the same process.
        assert!(r.is_ours(100, Some(1000)));
        assert!(!r.is_ours(100, Some(1001)));
        assert!(!r.is_ours(100, None));
        // Recorded child: only with the recorded time.
        assert!(r.is_ours(200, Some(1005)));
        assert!(!r.is_ours(200, Some(2000)));
        // A process that existed before the launch: never, whatever its time says.
        assert!(!r.is_ours(50, Some(5000)));
        assert!(!r.is_ours(4, Some(1000)));
        // A new process: created at/after the launch only.
        assert!(r.is_ours(777, Some(1000)));
        assert!(r.is_ours(777, Some(9999)));
        assert!(!r.is_ours(777, Some(999)));
        assert!(!r.is_ours(777, None));
        assert!(!r.is_ours(0, Some(5000)));
    }

    #[test]
    fn unknown_launch_time() {
        let mut r = LaunchRecord::new(100, None, BTreeSet::new());
        r.remember(200, Some(1005));
        assert!(r.known.is_empty());
        assert!(!r.is_ours(100, Some(1000)));
        assert!(!r.is_ours(200, Some(1005)));
        assert!(!r.is_ours(777, Some(u64::MAX - 1)));
    }

    #[test]
    fn remember_filters() {
        let mut r = rec();
        r.remember(50, Some(2000)); // existed before
        r.remember(60, Some(10)); // older than the launch
        r.remember(61, None);
        assert_eq!(r.known.keys().copied().collect::<Vec<_>>(), vec![100, 200]);
    }

    #[test]
    fn tree_now() {
        let r = rec();
        let times: BTreeMap<u32, u64> =
            [(100, 1000), (200, 1005), (201, 1010), (202, 1003), (300, 1020), (301, 1030), (400, 900), (500, 1200)]
                .into_iter()
                .collect();
        let created = |p: u32| times.get(&p).copied();
        // 201: child of 200 (ours). 202: child of 200 but older than it (pid reuse) → no.
        // 300: existed before → no; so its child 301 is not reached. 400: old. 500: unrelated
        // parent 400.
        let pairs = [(100, 4), (200, 100), (201, 200), (202, 200), (300, 100), (301, 300), (400, 4), (500, 400)];
        let t = r.alive_tree(&pairs, created);
        assert_eq!(t.keys().copied().collect::<Vec<_>>(), vec![100, 200, 201]);
        // The launched process exited and its pid was reused: its children are not reached
        // through it, but recorded ones still count.
        let reused = |p: u32| if p == 100 { Some(5000) } else { times.get(&p).copied() };
        let t = r.alive_tree(&pairs, reused);
        assert_eq!(t.keys().copied().collect::<Vec<_>>(), vec![200, 201]);
        // Grandchildren are found in any pair order.
        let pairs = [(203, 201), (201, 200)];
        let deep = |p: u32| if p == 203 { Some(1011) } else { times.get(&p).copied() };
        assert_eq!(r.alive_tree(&pairs, deep).keys().copied().collect::<Vec<_>>(), vec![100, 200, 201, 203]);
        // Nothing alive.
        assert!(r.alive_tree(&[], |_| None).is_empty());
    }
}
