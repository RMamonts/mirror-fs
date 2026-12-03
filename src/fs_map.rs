use std::collections::{BTreeSet, HashMap};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use nfs_mamont::vfs;
use nfs_mamont::vfs::file;

/// Bidirectional map between local filesystem objects and opaque NFSv3 file handles.
///
/// Objects are keyed by `(st_dev, st_ino)` ([`ObjectKey`]) so hard links share a
/// single handle, and each key tracks all known relative path aliases under `root`.
/// Handle payload `1` is reserved for the export root.
#[derive(Debug)]
pub struct FsMap {
    root: PathBuf,
    backend_id: file::BackendId,
    next_id: u64,
    id_to_key: HashMap<u64, ObjectKey>,
    key_to_id: HashMap<ObjectKey, u64>,
    key_to_paths: HashMap<ObjectKey, BTreeSet<PathBuf>>,
    relative_to_key: HashMap<PathBuf, ObjectKey>,
}

/// Host filesystem identity `(st_dev, st_ino)` for a cached object.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct ObjectKey {
    pub(crate) dev: u64,
    pub(crate) ino: u64,
}

impl ObjectKey {
    pub(crate) fn from_metadata(metadata: &std::fs::Metadata) -> Self {
        Self { dev: metadata.dev(), ino: metadata.ino() }
    }

    pub(crate) fn for_path(path: &Path) -> Result<Self, vfs::Error> {
        let metadata = std::fs::symlink_metadata(path).map_err(FsMap::map_io_error)?;
        Ok(Self::from_metadata(&metadata))
    }
}

/// Candidate paths returned from a read-locked [`FsMap`] lookup so the caller
/// can `lstat` outside the lock.
pub(crate) enum HandleCandidates {
    /// The handle refers to the export root (`id == 1`).
    Root(PathBuf),
    /// The handle refers to a non-root object with one or more known path aliases.
    Paths { id: u64, key: ObjectKey, paths: Vec<PathBuf> },
}

impl FsMap {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            backend_id: file::BackendId::new(0, 0),
            next_id: 2,
            id_to_key: HashMap::new(),
            key_to_id: HashMap::new(),
            key_to_paths: HashMap::new(),
            relative_to_key: HashMap::new(),
        }
    }

    /// Sets the backend id encoded into the first byte of every handle.
    pub fn set_backend_id(&mut self, id: file::BackendId) {
        self.backend_id = id;
    }

    pub fn root_handle(&self) -> file::Handle {
        self.encode_handle(1)
    }

    pub fn path_for_handle(&self, handle: &file::Handle) -> Result<PathBuf, vfs::Error> {
        let id = self.decode_handle(handle)?;
        if id == 1 {
            return Ok(self.root.clone());
        }

        let key = self.id_to_key.get(&id).ok_or(vfs::Error::StaleFile)?;
        let paths = self.key_to_paths.get(key).ok_or(vfs::Error::StaleFile)?;

        // Prefer a live path, but do not mutate mappings here.
        // During in-flight rename/unlink operations another task may still update
        // aliases; eager pruning here can invalidate a valid handle and cause EIO.
        for relative in paths {
            let full = self.to_full_path(relative);
            if let Ok(meta) = std::fs::symlink_metadata(&full) {
                if ObjectKey::from_metadata(&meta) == *key {
                    return Ok(full);
                }
            }
        }

        Err(vfs::Error::StaleFile)
    }

    pub(crate) fn candidate_paths_for_handle(
        &self,
        handle: &file::Handle,
    ) -> Result<HandleCandidates, vfs::Error> {
        let id = self.decode_handle(handle)?;
        if id == 1 {
            return Ok(HandleCandidates::Root(self.root.clone()));
        }

        // Multiple paths occur for hard links sharing the same `(dev, ino)` key
        let key = self.id_to_key.get(&id).copied().ok_or(vfs::Error::StaleFile)?;
        let paths = self.key_to_paths.get(&key).ok_or(vfs::Error::StaleFile)?;
        let full_paths = paths.iter().map(|rel| self.to_full_path(rel)).collect();
        Ok(HandleCandidates::Paths { id, key, paths: full_paths })
    }

    pub(crate) fn prune_stale_paths(
        &mut self,
        id: u64,
        key: ObjectKey,
        stale_full_paths: &[PathBuf],
    ) {
        if self.id_to_key.get(&id) != Some(&key) {
            return;
        }
        for full in stale_full_paths {
            let Ok(relative) = full.strip_prefix(&self.root) else {
                continue;
            };
            if self.relative_to_key.get(relative) == Some(&key) {
                self.relative_to_key.remove(relative);
                if let Some(paths) = self.key_to_paths.get_mut(&key) {
                    paths.remove(relative);
                }
            }
        }
        if self.key_to_paths.get(&key).is_some_and(BTreeSet::is_empty) {
            self.key_to_paths.remove(&key);
            if self.key_to_id.get(&key) == Some(&id) {
                self.key_to_id.remove(&key);
            }
            self.id_to_key.remove(&id);
        }
    }

    pub(crate) fn relative_path(&self, path: &Path) -> Result<PathBuf, vfs::Error> {
        path.strip_prefix(&self.root).map(Path::to_path_buf).map_err(|_| vfs::Error::BadFileHandle)
    }

    pub(crate) fn lookup_handle(&self, relative: &Path, key: ObjectKey) -> Option<file::Handle> {
        if relative.as_os_str().is_empty() {
            return Some(self.root_handle());
        }
        let id = self.key_to_id.get(&key).copied()?;
        if self.relative_to_key.get(relative) == Some(&key)
            && self.key_to_paths.get(&key).is_some_and(|paths| paths.contains(relative))
        {
            Some(self.encode_handle(id))
        } else {
            None
        }
    }

    pub(crate) fn ensure_handle_for_relative(
        &mut self,
        relative: PathBuf,
        key: ObjectKey,
    ) -> file::Handle {
        if relative.as_os_str().is_empty() {
            return self.root_handle();
        }

        if let Some(id) = self.key_to_id.get(&key).copied() {
            self.key_to_paths.entry(key).or_default().insert(relative.clone());
            self.relative_to_key.insert(relative, key);
            return self.encode_handle(id);
        }

        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        if self.next_id <= 1 {
            self.next_id = 2;
        }
        let mut paths = BTreeSet::new();
        paths.insert(relative.clone());

        self.id_to_key.insert(id, key);
        self.key_to_id.insert(key, id);
        self.key_to_paths.insert(key, paths);
        self.relative_to_key.insert(relative, key);
        self.encode_handle(id)
    }

    pub fn ensure_handle_for_path(&mut self, path: &Path) -> Result<file::Handle, vfs::Error> {
        let relative = self.relative_path(path)?;
        if relative.as_os_str().is_empty() {
            return Ok(self.root_handle());
        }
        let key = ObjectKey::for_path(path)?;
        Ok(self.ensure_handle_for_relative(relative, key))
    }

    pub(crate) fn ensure_handles_for_paths(
        &mut self,
        items: &[(PathBuf, ObjectKey)],
    ) -> Vec<Result<file::Handle, vfs::Error>> {
        items
            .iter()
            .map(|(path, key)| {
                let relative = self.relative_path(path)?;
                Ok(self.ensure_handle_for_relative(relative, *key))
            })
            .collect()
    }

    pub fn remove_path(&mut self, path: &Path) {
        let Ok(relative) = path.strip_prefix(&self.root) else {
            return;
        };
        let relative = relative.to_path_buf();

        let to_remove = self
            .relative_to_key
            .keys()
            .filter(|known_relative| {
                *known_relative == &relative || known_relative.starts_with(&relative)
            })
            .cloned()
            .collect::<Vec<_>>();

        for known_relative in to_remove {
            let Some(key) = self.relative_to_key.remove(&known_relative) else {
                continue;
            };
            if let Some(paths) = self.key_to_paths.get_mut(&key) {
                paths.remove(&known_relative);
                if paths.is_empty() {
                    self.key_to_paths.remove(&key);
                    if let Some(id) = self.key_to_id.remove(&key) {
                        self.id_to_key.remove(&id);
                    }
                }
            }
        }
    }

    pub fn rename_path(&mut self, from: &Path, to: &Path) -> Result<(), vfs::Error> {
        let from_relative =
            from.strip_prefix(&self.root).map_err(|_| vfs::Error::BadFileHandle)?.to_path_buf();
        let to_relative =
            to.strip_prefix(&self.root).map_err(|_| vfs::Error::BadFileHandle)?.to_path_buf();

        let updates = self
            .relative_to_key
            .iter()
            .filter_map(|(known_relative, key)| {
                if known_relative == &from_relative || known_relative.starts_with(&from_relative) {
                    let suffix = known_relative.strip_prefix(&from_relative).ok()?.to_path_buf();
                    let mut replacement = to_relative.clone();
                    if !suffix.as_os_str().is_empty() {
                        replacement.push(suffix);
                    }
                    Some((known_relative.clone(), *key, replacement))
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();

        for (old_relative, key, new_relative) in updates {
            self.relative_to_key.remove(&old_relative);
            self.relative_to_key.insert(new_relative.clone(), key);

            if let Some(paths) = self.key_to_paths.get_mut(&key) {
                paths.remove(&old_relative);
                paths.insert(new_relative);
            }
        }

        Ok(())
    }

    fn to_full_path(&self, relative: &Path) -> PathBuf {
        if relative.as_os_str().is_empty() {
            self.root.clone()
        } else {
            self.root.join(relative)
        }
    }

    fn encode_handle(&self, id: u64) -> file::Handle {
        file::Handle::new(self.backend_id, id.to_be_bytes())
    }

    fn decode_handle(&self, handle: &file::Handle) -> Result<u64, vfs::Error> {
        if handle.backend_id() != self.backend_id {
            return Err(vfs::Error::StaleFile);
        }
        let id = u64::from_be_bytes(handle.payload());
        if id == 0 {
            Err(vfs::Error::BadFileHandle)
        } else {
            Ok(id)
        }
    }

    fn map_io_error(error: std::io::Error) -> vfs::Error {
        match error.kind() {
            std::io::ErrorKind::NotFound => vfs::Error::NoEntry,
            std::io::ErrorKind::PermissionDenied => vfs::Error::Access,
            std::io::ErrorKind::InvalidInput | std::io::ErrorKind::InvalidData => {
                vfs::Error::InvalidArgument
            }
            _ => vfs::Error::IO,
        }
    }
}
