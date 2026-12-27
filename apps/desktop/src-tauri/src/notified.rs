//! The per-instance "already notified" state, persisted at `<dir>/<instance-id>.json`. No Tauri
//! types.
//!
//! It holds the high-water mark (the newest `created_at` already handled, in microseconds since
//! the Unix epoch) and the newest [`MAX_IDS`] seen item ids. A missing or corrupt file loads
//! as empty and `fresh`: the first reconcile then records the backlog without notifying it.

use std::collections::{HashSet, VecDeque};
use std::io::Write;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// How many seen ids are kept (the oldest are evicted). Well above the most items one pass lists
/// (`MAX_PAGES` x `PAGE_LIMIT` = 2000), so an id still listed is not evicted by a pass.
pub const MAX_IDS: usize = 5000;

/// The in-memory state of one instance.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotifiedState {
    /// Oldest first.
    ids: VecDeque<String>,
    high_water: Option<i64>,
    #[serde(skip)]
    index: HashSet<String>,
}

impl NotifiedState {
    fn reindex(&mut self) {
        while self.ids.len() > MAX_IDS {
            self.ids.pop_front();
        }
        self.index = self.ids.iter().cloned().collect();
    }

    #[must_use]
    pub fn contains(&self, id: &str) -> bool {
        self.index.contains(id)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    /// Records an id; the oldest ones beyond [`MAX_IDS`] are evicted.
    pub fn insert(&mut self, id: &str) {
        if self.index.contains(id) {
            return;
        }
        self.ids.push_back(id.to_owned());
        self.index.insert(id.to_owned());
        if self.ids.len() > MAX_IDS
            && let Some(old) = self.ids.pop_front()
        {
            self.index.remove(&old);
        }
    }

    /// The newest `created_at` (microseconds) handled so far.
    #[must_use]
    pub const fn high_water(&self) -> Option<i64> {
        self.high_water
    }

    /// Advances the mark; it never moves back.
    pub fn set_high_water(&mut self, micros: i64) {
        if self.high_water.is_none_or(|current| micros > current) {
            self.high_water = Some(micros);
        }
    }
}

/// What [`NotifiedStore::load`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loaded {
    pub state: NotifiedState,
    /// No usable file existed (missing or corrupt): do not notify the existing backlog.
    pub fresh: bool,
}

/// The files of all instances, one per instance id.
#[derive(Debug, Clone)]
pub struct NotifiedStore {
    dir: PathBuf,
}

fn safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

impl NotifiedStore {
    #[must_use]
    pub const fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    fn path(&self, instance_id: &str) -> Option<PathBuf> {
        safe_id(instance_id).then(|| self.dir.join(format!("{instance_id}.json")))
    }

    /// Reads the state; anything wrong gives an empty, fresh state.
    #[must_use]
    pub fn load(&self, instance_id: &str) -> Loaded {
        let fresh = Loaded {
            state: NotifiedState::default(),
            fresh: true,
        };
        let Some(path) = self.path(instance_id) else {
            return fresh;
        };
        let Ok(bytes) = std::fs::read(path) else {
            return fresh;
        };
        match serde_json::from_slice::<NotifiedState>(&bytes) {
            Ok(mut state) => {
                state.reindex();
                Loaded {
                    state,
                    fresh: false,
                }
            }
            Err(_) => fresh,
        }
    }

    /// Writes the state atomically (temporary file, then rename).
    ///
    /// # Errors
    /// An invalid instance id or an I/O error.
    pub fn save(&self, instance_id: &str, state: &NotifiedState) -> std::io::Result<()> {
        let path = self
            .path(instance_id)
            .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
        std::fs::create_dir_all(&self.dir)?;
        let tmp = self.dir.join(format!("{instance_id}.json.tmp"));
        let body = serde_json::to_vec(state).map_err(std::io::Error::other)?;
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(&body)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, path).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
    }

    /// Deletes the instance's file; a missing one is not an error.
    ///
    /// # Errors
    /// An I/O error other than "not found".
    pub fn forget(&self, instance_id: &str) -> std::io::Result<()> {
        let Some(path) = self.path(instance_id) else {
            return Ok(());
        };
        match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_file_is_fresh_and_empty() {
        let dir = tempfile::tempdir().unwrap();
        let store = NotifiedStore::new(dir.path().join("notified"));
        let loaded = store.load("inst-a");
        assert!(loaded.fresh);
        assert_eq!(loaded.state.high_water(), None);
        assert_eq!(loaded.state.len(), 0);
    }

    #[test]
    fn a_state_round_trips_through_the_directory() {
        let dir = tempfile::tempdir().unwrap();
        let store = NotifiedStore::new(dir.path().join("notified"));
        let mut state = NotifiedState::default();
        state.insert("i-1");
        state.insert("i-2");
        state.set_high_water(1_700_000_000_123_456);
        store.save("inst-a", &state).unwrap();
        let loaded = store.load("inst-a");
        assert!(!loaded.fresh);
        assert!(loaded.state.contains("i-1") && loaded.state.contains("i-2"));
        assert_eq!(loaded.state.high_water(), Some(1_700_000_000_123_456));
    }

    #[test]
    fn the_bound_evicts_the_oldest_ids() {
        let mut state = NotifiedState::default();
        for n in 0..(MAX_IDS + 10) {
            state.insert(&format!("id-{n}"));
        }
        assert_eq!(state.len(), MAX_IDS);
        assert!(!state.contains("id-0"));
        assert!(!state.contains("id-9"));
        assert!(state.contains("id-10"));
        assert!(state.contains(&format!("id-{}", MAX_IDS + 9)));
    }

    #[test]
    fn inserting_twice_keeps_one_copy() {
        let mut state = NotifiedState::default();
        state.insert("a");
        state.insert("a");
        assert_eq!(state.len(), 1);
    }

    #[test]
    fn the_high_water_mark_never_moves_back() {
        let mut state = NotifiedState::default();
        state.set_high_water(10);
        state.set_high_water(5);
        assert_eq!(state.high_water(), Some(10));
    }

    #[test]
    fn a_corrupt_file_is_fresh_and_empty() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("notified");
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("inst-a.json"), b"{ not json").unwrap();
        let loaded = NotifiedStore::new(base).load("inst-a");
        assert!(loaded.fresh);
        assert_eq!(loaded.state.len(), 0);
        assert_eq!(loaded.state.high_water(), None);
    }

    #[test]
    fn forget_removes_the_file_and_a_missing_one_is_fine() {
        let dir = tempfile::tempdir().unwrap();
        let store = NotifiedStore::new(dir.path().join("notified"));
        let mut state = NotifiedState::default();
        state.insert("x");
        store.save("inst-a", &state).unwrap();
        store.forget("inst-a").unwrap();
        assert!(store.load("inst-a").fresh);
        store.forget("inst-a").unwrap();
    }

    #[test]
    fn one_instances_ids_never_appear_in_another() {
        let dir = tempfile::tempdir().unwrap();
        let store = NotifiedStore::new(dir.path().join("notified"));
        let mut state = NotifiedState::default();
        state.insert("secret-id");
        store.save("inst-a", &state).unwrap();
        let other = store.load("inst-b");
        assert!(other.fresh);
        assert!(!other.state.contains("secret-id"));
    }

    #[test]
    fn an_unsafe_instance_id_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let store = NotifiedStore::new(dir.path().join("notified"));
        let state = NotifiedState::default();
        assert!(store.save("../evil", &state).is_err());
        assert!(store.save("", &state).is_err());
        assert!(store.load("../evil").fresh);
    }

    #[test]
    fn a_save_leaves_no_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("notified");
        let store = NotifiedStore::new(base.clone());
        store.save("inst-a", &NotifiedState::default()).unwrap();
        let names: Vec<String> = std::fs::read_dir(&base)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["inst-a.json".to_owned()]);
    }
}
