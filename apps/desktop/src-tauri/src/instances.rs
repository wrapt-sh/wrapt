//! The instance model and its JSON store. No Tauri types.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::origin::{Origin, OriginError};

const MAX_NAME_CHARS: usize = 80;

/// One registered Wrapt instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Instance {
    /// UUID v4; also the window label suffix, the keychain account and the data store name.
    pub id: String,
    pub name: String,
    pub origin: Origin,
    /// Unix seconds of the last time the user opened it.
    pub last_used: u64,
    /// The entry of the server this app runs on this computer. At most one entry has it; an
    /// older list without the field loads as `false`.
    #[serde(default)]
    pub local: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    #[error("{0}")]
    Origin(#[from] OriginError),
    #[error("the name must be 1 to 80 characters without line breaks")]
    Name,
    #[error("that instance is already registered")]
    Duplicate,
    #[error("there is already an entry for the Wrapt on this computer")]
    LocalExists,
    #[error("no such instance")]
    NotFound,
    #[error("the instance list could not be read or written ({0:?})")]
    Io(std::io::ErrorKind),
}

impl From<std::io::Error> for StoreError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e.kind())
    }
}

/// The directory of one instance's isolated web data (Windows and Linux; macOS uses a data store
/// identifier instead).
#[must_use]
pub fn store_dir(base: &Path, id: &str) -> PathBuf {
    base.join("stores").join(id)
}

/// An instance that was removed from the list but whose credential or stored web data may still
/// exist. It stays in the [`RemovalLog`] until every cleanup step has succeeded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Removal {
    pub id: String,
    /// The origin text, to refuse re-adding it while its old data is still around.
    pub origin: String,
    /// Sign-out journal only: the server confirmed the revoke (204 or 401), so recovery goes
    /// straight to the local cleanup. Entries of older builds have no field and count as not
    /// revoked.
    #[serde(default)]
    pub revoked: bool,
}

/// The removals still to finish, in memory and in `removals.json` next to the instance list.
#[derive(Debug)]
pub struct RemovalLog {
    path: PathBuf,
    items: Vec<Removal>,
}

impl RemovalLog {
    /// Opens the log; a missing file is empty and an unreadable one is set aside as `.corrupt`.
    ///
    /// # Errors
    /// [`StoreError::Io`] when the file cannot be read or set aside.
    pub fn open(path: PathBuf) -> Result<Self, StoreError> {
        let items = match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<Vec<Removal>>(&bytes) {
                Ok(items) if items.iter().all(|r| valid_id(&r.id)) => items,
                _ => {
                    let mut aside = path.clone().into_os_string();
                    aside.push(".corrupt");
                    std::fs::rename(&path, PathBuf::from(aside))?;
                    Vec::new()
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e.into()),
        };
        Ok(Self { path, items })
    }

    /// An empty log that will be written to `path`.
    #[must_use]
    pub const fn empty(path: PathBuf) -> Self {
        Self {
            path,
            items: Vec::new(),
        }
    }

    #[must_use]
    pub fn list(&self) -> &[Removal] {
        &self.items
    }

    #[must_use]
    pub fn get(&self, id: &str) -> Option<&Removal> {
        self.items.iter().find(|r| r.id == id)
    }

    /// Records a removal (once per id) and persists it.
    ///
    /// # Errors
    /// A write failure (nothing is recorded then).
    pub fn add(&mut self, removal: Removal) -> Result<(), StoreError> {
        if self.get(&removal.id).is_some() {
            return Ok(());
        }
        self.items.push(removal);
        if let Err(e) = self.save() {
            self.items.pop();
            return Err(e);
        }
        Ok(())
    }

    /// Records that the entry's server-side revoke was confirmed and persists that.
    ///
    /// # Errors
    /// A write failure (the entry stays unrevoked then).
    pub fn mark_revoked(&mut self, id: &str) -> Result<(), StoreError> {
        let Some(item) = self.items.iter_mut().find(|r| r.id == id) else {
            return Ok(());
        };
        if item.revoked {
            return Ok(());
        }
        item.revoked = true;
        if let Err(e) = self.save() {
            if let Some(item) = self.items.iter_mut().find(|r| r.id == id) {
                item.revoked = false;
            }
            return Err(e);
        }
        Ok(())
    }

    /// Forgets a finished removal and persists that.
    ///
    /// # Errors
    /// A write failure (the removal stays recorded then).
    pub fn finish(&mut self, id: &str) -> Result<(), StoreError> {
        let Some(at) = self.items.iter().position(|r| r.id == id) else {
            return Ok(());
        };
        let done = self.items.remove(at);
        if let Err(e) = self.save() {
            self.items.insert(at, done);
            return Err(e);
        }
        Ok(())
    }

    fn save(&self) -> Result<(), StoreError> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut tmp = self.path.clone().into_os_string();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        let json = serde_json::to_vec_pretty(&self.items)
            .map_err(|_| StoreError::Io(std::io::ErrorKind::InvalidData))?;
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}

/// The list in memory and in `instances.json`.
#[derive(Debug)]
pub struct InstanceStore {
    path: PathBuf,
    items: Vec<Instance>,
}

impl InstanceStore {
    /// Opens the store. A missing file is an empty list. A file that is not a valid list (or has
    /// an entry with an invalid origin or id) is renamed to `<file>.corrupt` and the list starts
    /// empty, so nothing is lost silently.
    ///
    /// # Errors
    /// [`StoreError::Io`] when the file cannot be read or set aside.
    pub fn open(path: PathBuf) -> Result<Self, StoreError> {
        let items = match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<Vec<Instance>>(&bytes) {
                Ok(items) if items.iter().all(|i| valid_id(&i.id)) => items,
                _ => {
                    let mut aside = path.clone().into_os_string();
                    aside.push(".corrupt");
                    std::fs::rename(&path, PathBuf::from(aside))?;
                    Vec::new()
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e.into()),
        };
        Ok(Self { path, items })
    }

    #[must_use]
    pub fn list(&self) -> &[Instance] {
        &self.items
    }

    #[must_use]
    pub fn get(&self, id: &str) -> Option<&Instance> {
        self.items.iter().find(|i| i.id == id)
    }

    /// The entry of the local server, if it has one.
    #[must_use]
    pub fn local(&self) -> Option<&Instance> {
        self.items.iter().find(|i| i.local)
    }

    #[must_use]
    pub fn find_by_origin(&self, origin: &Origin) -> Option<&Instance> {
        self.items.iter().find(|i| &i.origin == origin)
    }

    /// Registers an instance.
    ///
    /// # Errors
    /// A bad origin or name, a duplicate origin, or a write failure.
    pub fn add(&mut self, name: &str, origin: &str, now: u64) -> Result<Instance, StoreError> {
        self.add_entry(name, origin, now, false)
    }

    /// Registers the entry of the local server (at most one).
    ///
    /// # Errors
    /// [`StoreError::LocalExists`] when there is one already; the errors of [`Self::add`].
    pub fn add_local(
        &mut self,
        name: &str,
        origin: &str,
        now: u64,
    ) -> Result<Instance, StoreError> {
        if self.local().is_some() {
            return Err(StoreError::LocalExists);
        }
        self.add_entry(name, origin, now, true)
    }

    fn add_entry(
        &mut self,
        name: &str,
        origin: &str,
        now: u64,
        local: bool,
    ) -> Result<Instance, StoreError> {
        let name = name.trim();
        if name.is_empty()
            || name.chars().count() > MAX_NAME_CHARS
            || name.chars().any(char::is_control)
        {
            return Err(StoreError::Name);
        }
        let origin = Origin::parse(origin)?;
        if self.find_by_origin(&origin).is_some() {
            return Err(StoreError::Duplicate);
        }
        let instance = Instance {
            id: uuid::Uuid::new_v4().to_string(),
            name: name.to_owned(),
            origin,
            last_used: now,
            local,
        };
        self.items.push(instance.clone());
        if let Err(e) = self.save() {
            self.items.pop();
            return Err(e);
        }
        Ok(instance)
    }

    /// The entry stops being the local one (it was re-pointed at another address).
    ///
    /// # Errors
    /// [`StoreError::NotFound`] or a write failure.
    pub fn clear_local(&mut self, id: &str) -> Result<(), StoreError> {
        let item = self
            .items
            .iter_mut()
            .find(|i| i.id == id)
            .ok_or(StoreError::NotFound)?;
        let was = item.local;
        item.local = false;
        if let Err(e) = self.save() {
            if let Some(item) = self.items.iter_mut().find(|i| i.id == id) {
                item.local = was;
            }
            return Err(e);
        }
        Ok(())
    }

    /// Gives the entry another origin and clears its `local` flag, in one write (id, name and
    /// `last_used` stay).
    ///
    /// # Errors
    /// [`StoreError::NotFound`]; [`StoreError::Duplicate`] when another entry has the origin; a
    /// write failure (the entry then stays as it was).
    pub fn repoint(&mut self, id: &str, origin: &Origin) -> Result<(), StoreError> {
        if self.items.iter().any(|i| i.id != id && &i.origin == origin) {
            return Err(StoreError::Duplicate);
        }
        let item = self
            .items
            .iter_mut()
            .find(|i| i.id == id)
            .ok_or(StoreError::NotFound)?;
        let was = (item.origin.clone(), item.local);
        item.origin = origin.clone();
        item.local = false;
        if let Err(e) = self.save() {
            if let Some(item) = self.items.iter_mut().find(|i| i.id == id) {
                (item.origin, item.local) = was;
            }
            return Err(e);
        }
        Ok(())
    }

    /// Sets `last_used`.
    ///
    /// # Errors
    /// [`StoreError::NotFound`] or a write failure.
    pub fn touch(&mut self, id: &str, now: u64) -> Result<(), StoreError> {
        let item = self
            .items
            .iter_mut()
            .find(|i| i.id == id)
            .ok_or(StoreError::NotFound)?;
        item.last_used = now;
        self.save()
    }

    /// Removes an instance and returns it.
    ///
    /// # Errors
    /// [`StoreError::NotFound`] or a write failure (the instance then stays listed).
    pub fn remove(&mut self, id: &str) -> Result<Instance, StoreError> {
        let at = self
            .items
            .iter()
            .position(|i| i.id == id)
            .ok_or(StoreError::NotFound)?;
        let gone = self.items.remove(at);
        if let Err(e) = self.save() {
            self.items.insert(at, gone);
            return Err(e);
        }
        Ok(gone)
    }

    fn save(&self) -> Result<(), StoreError> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut tmp = self.path.clone().into_os_string();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        let json = serde_json::to_vec_pretty(&self.items)
            .map_err(|_| StoreError::Io(std::io::ErrorKind::InvalidData))?;
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}

fn valid_id(id: &str) -> bool {
    uuid::Uuid::parse_str(id).is_ok_and(|u| u.hyphenated().to_string() == id)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, InstanceStore) {
        let dir = tempfile::tempdir().unwrap();
        let s = InstanceStore::open(dir.path().join("instances.json")).unwrap();
        (dir, s)
    }

    #[test]
    fn repoint_changes_the_origin_and_the_flag_in_one_write_and_keeps_the_rest() {
        let (d, mut s) = store();
        let local = s.add_local("This Mac", "http://127.0.0.1:7300", 5).unwrap();
        let other = s.add("Other", "https://other.example", 6).unwrap();
        let new = Origin::parse("https://wrapt.example").unwrap();
        s.repoint(&local.id, &new).unwrap();
        let moved = s.get(&local.id).unwrap();
        assert_eq!(moved.origin, new);
        assert!(!moved.local);
        assert_eq!((moved.name.as_str(), moved.last_used), ("This Mac", 5));
        assert!(s.local().is_none());
        let again = InstanceStore::open(d.path().join("instances.json")).unwrap();
        assert_eq!(again.list(), s.list());
        // Another entry's origin, an unknown id and the entry's own origin.
        assert_eq!(
            s.repoint(&local.id, &other.origin),
            Err(StoreError::Duplicate)
        );
        let fresh = Origin::parse("https://fresh.example").unwrap();
        assert_eq!(s.repoint("nope", &fresh), Err(StoreError::NotFound));
        s.repoint(&local.id, &new).unwrap();
    }

    #[test]
    fn empty_when_no_file() {
        let (_d, s) = store();
        assert!(s.list().is_empty());
    }

    #[test]
    fn add_validates_and_persists() {
        let (d, mut s) = store();
        let a = s.add("Acme", "https://ACME.example/", 10).unwrap();
        assert_eq!(a.origin.as_str(), "https://acme.example");
        assert_eq!(a.name, "Acme");
        assert_eq!(a.last_used, 10);
        assert!(uuid::Uuid::parse_str(&a.id).is_ok());
        let again = InstanceStore::open(d.path().join("instances.json")).unwrap();
        assert_eq!(again.list(), s.list());
        assert_eq!(again.get(&a.id).unwrap().name, "Acme");
    }

    #[test]
    fn duplicates_are_refused_by_origin() {
        let (_d, mut s) = store();
        s.add("A", "https://acme.example", 1).unwrap();
        assert_eq!(
            s.add("B", "https://acme.example/", 2),
            Err(StoreError::Duplicate)
        );
        assert_eq!(s.list().len(), 1);
    }

    #[test]
    fn bad_input_is_refused() {
        let (_d, mut s) = store();
        assert!(matches!(
            s.add("A", "http://acme.example", 1),
            Err(StoreError::Origin(_))
        ));
        assert_eq!(s.add("   ", "https://a.example", 1), Err(StoreError::Name));
        assert_eq!(
            s.add(&"x".repeat(81), "https://a.example", 1),
            Err(StoreError::Name)
        );
        assert_eq!(s.add("a\nb", "https://a.example", 1), Err(StoreError::Name));
        assert!(s.list().is_empty());
    }

    #[test]
    fn name_is_trimmed() {
        let (_d, mut s) = store();
        assert_eq!(
            s.add("  Acme  ", "https://a.example", 1).unwrap().name,
            "Acme"
        );
    }

    #[test]
    fn touch_updates_last_used() {
        let (d, mut s) = store();
        let a = s.add("A", "https://a.example", 1).unwrap();
        s.touch(&a.id, 99).unwrap();
        assert_eq!(s.get(&a.id).unwrap().last_used, 99);
        assert_eq!(
            InstanceStore::open(d.path().join("instances.json"))
                .unwrap()
                .get(&a.id)
                .unwrap()
                .last_used,
            99
        );
        assert_eq!(s.touch("nope", 1), Err(StoreError::NotFound));
    }

    #[test]
    fn remove_returns_the_instance_and_persists() {
        let (d, mut s) = store();
        let a = s.add("A", "https://a.example", 1).unwrap();
        let b = s.add("B", "https://b.example", 1).unwrap();
        let gone = s.remove(&a.id).unwrap();
        assert_eq!(gone.id, a.id);
        assert_eq!(s.list().len(), 1);
        assert_eq!(s.remove(&a.id), Err(StoreError::NotFound));
        let again = InstanceStore::open(d.path().join("instances.json")).unwrap();
        assert_eq!(again.list()[0].id, b.id);
    }

    #[test]
    fn find_by_origin() {
        let (_d, mut s) = store();
        let a = s.add("A", "https://a.example:8443", 1).unwrap();
        let o = Origin::parse("https://a.example:8443").unwrap();
        assert_eq!(s.find_by_origin(&o).unwrap().id, a.id);
        assert!(
            s.find_by_origin(&Origin::parse("https://a.example").unwrap())
                .is_none()
        );
    }

    #[test]
    fn corrupt_file_is_set_aside_not_lost() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("instances.json");
        std::fs::write(&path, b"{not json").unwrap();
        let mut s = InstanceStore::open(path.clone()).unwrap();
        assert!(s.list().is_empty());
        assert_eq!(
            std::fs::read(dir.path().join("instances.json.corrupt")).unwrap(),
            b"{not json"
        );
        s.add("A", "https://a.example", 1).unwrap();
        assert_eq!(InstanceStore::open(path).unwrap().list().len(), 1);
    }

    #[test]
    fn a_stored_entry_with_a_bad_origin_counts_as_corrupt() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("instances.json");
        std::fs::write(
            &path,
            br#"[{"id":"x","name":"n","origin":"http://evil.example","last_used":0}]"#,
        )
        .unwrap();
        let s = InstanceStore::open(path).unwrap();
        assert!(s.list().is_empty());
    }

    #[test]
    fn an_older_list_without_the_flag_loads_with_local_false() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("instances.json");
        std::fs::write(
            &path,
            br#"[{"id":"0190a1b2-0000-4000-8000-000000000001","name":"n","origin":"https://a.example","last_used":3}]"#,
        )
        .unwrap();
        let s = InstanceStore::open(path).unwrap();
        assert_eq!(s.list().len(), 1);
        assert!(!s.list()[0].local);
        assert!(s.local().is_none());
    }

    #[test]
    fn a_plain_add_is_never_local() {
        let (_d, mut s) = store();
        assert!(!s.add("A", "https://a.example", 1).unwrap().local);
    }

    #[test]
    fn at_most_one_entry_is_local_and_the_flag_persists() {
        let (d, mut s) = store();
        let a = s.add_local("This Mac", "http://127.0.0.1:7300", 5).unwrap();
        assert!(a.local);
        assert_eq!(s.local().unwrap().id, a.id);
        assert_eq!(
            s.add_local("Again", "http://127.0.0.1:7301", 6),
            Err(StoreError::LocalExists)
        );
        assert_eq!(s.list().len(), 1);
        let again = InstanceStore::open(d.path().join("instances.json")).unwrap();
        assert!(again.local().unwrap().local);
    }

    #[test]
    fn a_local_entry_still_refuses_a_duplicate_origin() {
        let (_d, mut s) = store();
        s.add("Typed by hand", "http://127.0.0.1:7300", 1).unwrap();
        assert_eq!(
            s.add_local("This Mac", "http://127.0.0.1:7300", 2),
            Err(StoreError::Duplicate)
        );
        assert!(s.local().is_none());
    }

    #[test]
    fn data_store_dir_is_per_instance() {
        let base = std::path::Path::new("/data");
        assert_eq!(
            store_dir(base, "abc"),
            std::path::PathBuf::from("/data/stores/abc")
        );
    }
}
