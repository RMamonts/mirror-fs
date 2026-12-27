// #![allow(clippy::result_large_err)]

use std::ffi::CString;
use std::fs::Metadata;
use std::io::{self, ErrorKind};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use nfs_mamont::auth::Credential;
use nfs_mamont::consts::nfsv3::{NFS3_COOKIEVERFSIZE, NFS3_CREATEVERFSIZE};
use nfs_mamont::vfs;
use nfs_mamont::vfs::file;
use nfs_mamont::vfs::read_dir;
use nfs_mamont::vfs::set_attr;
use nfs_mamont::vfs::write;

use crate::auth;
use crate::fs_map::FsMap;

mod access_impl;
mod commit_impl;
mod create_impl;
mod fs_info_impl;
mod fs_stat_impl;
mod get_attr_impl;
mod link_impl;
mod lookup_impl;
mod mk_dir_impl;
mod mk_node_impl;
mod path_conf_impl;
mod read_dir_impl;
mod read_dir_plus_impl;
mod read_impl;
mod read_link_impl;
mod remove_impl;
mod rename_impl;
mod rm_dir_impl;
mod set_attr_impl;
mod symlink_impl;
mod write_impl;

const READ_WRITE_MAX: u32 = 64 * 1024;
const READ_DIR_PREF: u32 = 8 * 1024;
const DEFAULT_SET_ATTR: set_attr::NewAttr = set_attr::NewAttr {
    mode: None,
    uid: None,
    gid: None,
    size: None,
    atime: set_attr::SetTime::DontChange,
    mtime: set_attr::SetTime::DontChange,
};
const MAX_NANOS_IN_SEC: u32 = 999_999_999;
/// Read/write/execute bits for owner, group, and other
pub const MODE_RWX_MASK: u32 = libc::S_IRWXU | libc::S_IRWXG | libc::S_IRWXO;

/// [`MODE_RWX_MASK`] plus setuid, setgid, and sticky bits
pub const MODE_FULL_MASK: u32 = MODE_RWX_MASK | (libc::S_ISUID | libc::S_ISGID | libc::S_ISVTX);

/// Monotonic per-instance tag mixed into reported `fs_id` values so separate
/// exports on the same host filesystem remain distinct to NFS clients.
static NEXT_FS_ID: AtomicU64 = AtomicU64::new(0);

const EMPTY_WCC: vfs::WccData = vfs::WccData { before: None, after: None };

#[derive(Debug)]
struct OpError(pub vfs::Error);

impl From<vfs::Error> for OpError {
    fn from(error: vfs::Error) -> Self {
        Self(error)
    }
}

impl From<std::io::Error> for OpError {
    fn from(error: std::io::Error) -> Self {
        Self(MirrorInner::io_error_to_vfs(&error))
    }
}

/// A handle resolved to its local path, `lstat` metadata, and NFSv3 attributes.
struct Resolved {
    pub path: PathBuf,
    pub meta: Metadata,
    pub attr: file::Attr,
}

impl Resolved {
    fn wcc_before(&self) -> Option<file::WccAttr> {
        Some(MirrorInner::wcc_attr_from_metadata(&self.meta))
    }
}

/// A validated directory handle resolved to its host path and pre-operation metadata.
struct DirContext<'a> {
    pub inner: &'a MirrorInner,
    pub path: PathBuf,
    pub meta: Metadata,
    pub attr: file::Attr,
    pub before: Option<file::WccAttr>,
}

struct DirError {
    pub error: vfs::Error,
    pub wcc: vfs::WccData,
}

impl DirContext<'_> {
    fn child_path(&self, name: &file::Name) -> PathBuf {
        let mut child = self.path.clone();
        child.push(name.as_str());
        child
    }

    fn wcc_data(&self) -> vfs::WccData {
        self.inner.wcc_data(&self.path, self.before)
    }
}

/// A file system implementation that mirrors a local directory.
#[derive(Debug, Clone)]
pub struct MirrorFS {
    inner: Arc<MirrorInner>,
}

/// Shared inner state for [`MirrorFS`], cloned into `spawn_blocking` tasks.
#[derive(Debug)]
struct MirrorInner {
    root: PathBuf,
    fsmap: RwLock<FsMap>,
    generation: u64,
    fs_id_tag: u64,
    authorizer: Arc<dyn auth::Authorizer>,
}

impl MirrorFS {
    /// Creates a new mirror file system with the given root path.
    ///
    /// `root_squash` disables remote root (UID 0) privileges when `true`.
    pub fn new(root: PathBuf, root_squash: bool) -> Self {
        let root = std::fs::canonicalize(&root).unwrap_or(root);
        let generation =
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO).as_nanos()
                as u64;
        // Linux kernel `dev_t` fits in the low 32 bits, leaving the high 32 bits
        // disjoint for the per-export tag.
        let fs_id_tag = NEXT_FS_ID.fetch_add(1, Ordering::Relaxed) << 32;
        let authorizer: Arc<dyn auth::Authorizer> =
            Arc::new(auth::posix::PosixAuthorizer::new(root_squash));
        Self {
            inner: Arc::new(MirrorInner {
                fsmap: RwLock::new(FsMap::new(root.clone())),
                root,
                generation,
                fs_id_tag,
                authorizer,
            }),
        }
    }

    /// Returns the root handle.
    pub fn root_handle(&self) -> file::Handle {
        self.inner.fsmap_read().expect("fsmap lock poisoned").root_handle()
    }

    /// Sets the backend id this file system is registered under.
    ///
    /// The id is assigned by the server when the file system is attached to a
    /// [`nfs_mamont::ServerContext`] and must be set before any handle is handed
    /// out: it is encoded into the first two bytes of every file handle.
    pub fn set_backend_id(&self, id: file::BackendId) {
        self.inner.fsmap_write().expect("fsmap lock poisoned").set_backend_id(id);
    }

    /// Returns a handle for a path under the mirror root.
    pub async fn handle_for_path(&self, path: &Path) -> Result<file::Handle, vfs::Error> {
        let path = path.to_path_buf();
        self.run_blocking(move |inner| inner.handle_for_path(&path)).await
    }

    /// Resolves `cred` (credential mapping + root squash, once) via the
    /// configured authorizer and stores it for reuse within a single procedure.
    fn credentials(&self, cred: &Credential) -> auth::Credentials {
        self.inner.authorizer.map_credentials(cred)
    }

    async fn run_blocking<F, T, E>(&self, f: F) -> Result<T, E>
    where
        F: FnOnce(&MirrorInner) -> Result<T, E> + Send + 'static,
        T: Send + 'static,
        E: From<vfs::Error> + Send + 'static,
    {
        let inner = Arc::clone(&self.inner);
        let mut handle = AbortOnDrop(tokio::task::spawn_blocking(move || f(&inner)));
        match (&mut handle.0).await {
            Ok(result) => result,
            Err(err) => {
                if err.is_panic() {
                    tracing::error!(error = %err, "VFS blocking task panicked");
                }
                Err(E::from(vfs::Error::ServerFault))
            }
        }
    }
}

/// Aborts a `spawn_blocking` task if the awaiting future is dropped before completion.
/// Tasks still queued in Tokio's blocking pool are cancelled and drop their captured state without running;
/// tasks already executing on a blocking thread still run to completion.
struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl MirrorInner {
    fn write_verifier(&self) -> write::Verifier {
        write::Verifier(self.generation.to_be_bytes())
    }

    fn cookie_verifier_for_attr(attr: &file::Attr) -> read_dir::CookieVerifier {
        let mut raw = [0u8; NFS3_COOKIEVERFSIZE];
        raw[..4].copy_from_slice(&attr.ctime.seconds.to_be_bytes());
        raw[4..].copy_from_slice(&attr.ctime.nanos.to_be_bytes());
        read_dir::CookieVerifier::new(raw)
    }

    fn fsmap_read(&self) -> Result<RwLockReadGuard<'_, FsMap>, vfs::Error> {
        self.fsmap.read().map_err(|_| {
            tracing::error!("FsMap lock poisoned");
            vfs::Error::ServerFault
        })
    }

    fn fsmap_write(&self) -> Result<RwLockWriteGuard<'_, FsMap>, vfs::Error> {
        self.fsmap.write().map_err(|_| {
            tracing::error!("FsMap lock poisoned");
            vfs::Error::ServerFault
        })
    }

    fn path_for_handle(&self, handle: &file::Handle) -> Result<PathBuf, vfs::Error> {
        self.fsmap_read()?.path_for_handle(handle)
    }

    fn handle_for_path(&self, path: &Path) -> Result<file::Handle, vfs::Error> {
        self.fsmap_write()?.ensure_handle_for_path(path)
    }

    /// Checks that the resolved caller holds the `access` intent on the object
    /// described by `meta`, returning [`vfs::Error::Access`] if disallowed.
    fn check_access(
        &self,
        creds: &auth::Credentials,
        meta: &Metadata,
        access: auth::Access,
    ) -> Result<(), vfs::Error> {
        let attr = self.attr_from_metadata(meta);
        if self.authorizer.allows(creds, &attr, access) {
            Ok(())
        } else {
            Err(vfs::Error::Access)
        }
    }

    /// Resolves `handle` to its path, `lstat` metadata, and attributes.
    fn resolve(&self, handle: &file::Handle) -> Result<Resolved, vfs::Error> {
        let path = self.path_for_handle(handle)?;
        let meta = Self::metadata(&path)?;
        let attr = self.attr_from_metadata(&meta);
        Ok(Resolved { path, meta, attr })
    }

    /// Verifies that the resolved caller holds the `access` intent on the
    /// object at `handle`, delegating the decision to the configured
    /// [`auth::Authorizer`].
    ///
    /// Handle resolution or metadata lookup may legitimately fail with a
    /// "does not exist"-style error before any permission decision is made; such
    /// errors surface as their natural [`vfs::Error`] and must be propagated by
    /// the caller as well. A permission failure is reported as [`vfs::Error::Access`].
    fn resolve_access(
        &self,
        creds: &auth::Credentials,
        handle: &file::Handle,
        access: auth::Access,
    ) -> Result<Resolved, vfs::Error> {
        let resolved = self.resolve(handle)?;
        if !self.authorizer.allows(creds, &resolved.attr, access) {
            return Err(vfs::Error::Access);
        }
        Ok(resolved)
    }

    /// Requires [`auth::Access::Read`]: read file data or list a directory.
    fn resolve_read(
        &self,
        creds: &auth::Credentials,
        handle: &file::Handle,
    ) -> Result<Resolved, vfs::Error> {
        self.resolve_access(creds, handle, auth::Access::Read)
    }

    /// Requires [`auth::Access::Modify`]: modify a file's contents or attributes.
    fn resolve_write(
        &self,
        creds: &auth::Credentials,
        handle: &file::Handle,
    ) -> Result<Resolved, vfs::Error> {
        self.resolve_access(creds, handle, auth::Access::Modify)
    }

    /// Resolves `handle`, checks if it is a directory and that `creds` holds `access` on it.
    fn resolve_dir_for(
        &self,
        creds: &auth::Credentials,
        handle: &file::Handle,
        access: auth::Access,
    ) -> Result<DirContext<'_>, DirError> {
        let path: PathBuf =
            self.path_for_handle(handle).map_err(|error| DirError { error, wcc: EMPTY_WCC })?;
        let meta = Self::metadata(&path).map_err(|error| DirError { error, wcc: EMPTY_WCC })?;
        let before = Some(Self::wcc_attr_from_metadata(&meta));

        let attr = self.attr_from_metadata(&meta);
        if let Err(error) = Self::validate_directory(&attr) {
            return Err(DirError { error, wcc: vfs::WccData { before, after: Some(attr) } });
        }

        if !self.authorizer.allows(creds, &attr, access) {
            return Err(DirError {
                error: vfs::Error::Access,
                wcc: vfs::WccData { before, after: Some(attr) },
            });
        }
        Ok(DirContext { inner: self, path, meta, attr, before })
    }

    /// Requires the caller to pass the sticky-bit check on `parent` against a
    /// victim with `victim_uid`, building `parent`'s attributes from a directory
    /// [`Metadata`]. Always succeeds when the sticky bit is unset.
    fn check_sticky(
        &self,
        creds: &auth::Credentials,
        parent_meta: &Metadata,
        victim_uid: u32,
    ) -> Result<(), vfs::Error> {
        let parent_attr = self.attr_from_metadata(parent_meta);
        if self.authorizer.sticky_allows(creds, &parent_attr, victim_uid) {
            Ok(())
        } else {
            Err(vfs::Error::Permission)
        }
    }

    /// Changes ownership of `path` without following a final symlink
    /// (NFS operations name the object itself, not its target).
    fn lchown(path: &Path, uid: Option<u32>, gid: Option<u32>) -> Result<(), vfs::Error> {
        std::os::unix::fs::lchown(path, uid, gid).map_err(|error| Self::io_error_to_vfs(&error))
    }

    /// Whether the server process can act as the superuser on the backing
    /// file system (needed to give objects away or create device nodes).
    fn server_is_privileged() -> bool {
        // SAFETY: geteuid(2) has no preconditions and cannot fail.
        unsafe { libc::geteuid() == 0 }
    }

    /// Owner and group for an object created by `caller` in a directory with
    /// metadata `parent`: the caller's uid, and the caller's gid unless the
    /// parent is set-group-ID, in which case the group is inherited from it.
    fn new_object_owner(caller: &auth::Credentials, parent: &Metadata) -> (u32, u32) {
        let gid = if parent.mode() & libc::S_ISGID != 0 { parent.gid() } else { caller.gid };
        (caller.uid, gid)
    }

    /// Strips `S_ISGID` from `new_attr.mode` for a non-directory whose
    /// effective group (`new_attr.gid`, or `default_gid` otherwise) is outside
    /// the unprivileged caller's groups.
    fn strip_sgid_for_non_dir(
        &self,
        creds: &auth::Credentials,
        default_gid: u32,
        new_attr: &mut set_attr::NewAttr,
    ) {
        if let Some(mode) = new_attr.mode {
            let gid = new_attr.gid.unwrap_or(default_gid);
            new_attr.mode = Some(self.authorizer.chmod_mode(creds, gid, mode));
        }
    }

    /// Checks whether `creds` is allowed to set `new_attr.uid`/`new_attr.gid` on
    /// a newly created object of type `file_type` in `dir`, before creating it
    /// on disk.
    fn check_create_chown(
        &self,
        dir: &DirContext<'_>,
        file_type: file::Type,
        new_attr: &set_attr::NewAttr,
        creds: &auth::Credentials,
    ) -> Result<(), vfs::Error> {
        if new_attr.uid.is_none() && new_attr.gid.is_none() {
            return Ok(());
        }
        let (uid, gid) = Self::new_object_owner(creds, &dir.meta);
        let prospective = file::Attr { file_type, uid, gid, ..dir.attr };
        if self.authorizer.chown_allows(creds, &prospective, new_attr.uid, new_attr.gid) {
            Ok(())
        } else {
            Err(vfs::Error::Permission)
        }
    }

    /// Sets ownership of an object freshly created in a directory with
    /// metadata `parent_meta` so that it reflects the NFS client's credentials
    /// rather than the server process identity (see [`Self::new_object_owner`]).
    ///
    /// When mirror-fs itself runs unprivileged it cannot give files away; the
    /// object then stays owned by the server user instead of failing the create.
    fn chown_to_caller(
        &self,
        parent_meta: &Metadata,
        path: &Path,
        creds: &auth::Credentials,
    ) -> Result<(), vfs::Error> {
        let (uid, gid) = Self::new_object_owner(creds, parent_meta);
        match Self::lchown(path, Some(uid), Some(gid)) {
            // Unprivileged servers get EPERM on the host and EINVAL for unmapped
            // uids/gids inside a user namespace.
            Err(vfs::Error::Permission | vfs::Error::InvalidArgument)
                if !Self::server_is_privileged() =>
            {
                Ok(())
            }
            result => result,
        }
    }

    /// Drops set-user/group-ID from `path` after the caller truncated it,
    /// reading current metadata so earlier attribute changes (e.g. `chown`) are
    /// reflected.
    fn kill_suid(&self, path: &Path, creds: &auth::Credentials) -> Result<(), vfs::Error> {
        let meta = Self::metadata(path)?;
        let attr = self.attr_from_metadata(&meta);
        let mode = self.authorizer.mode_after_write(creds, &attr);
        if mode == attr.mode {
            return Ok(());
        }
        Self::chmod(path, mode)
    }

    /// Drops set-user/group-ID on an already-open regular `file` after a write using already open FD
    fn kill_suid_file(
        &self,
        file: &std::fs::File,
        creds: &auth::Credentials,
    ) -> Result<(), vfs::Error> {
        let meta = file.metadata().map_err(|error| Self::io_error_to_vfs(&error))?;
        let attr = self.attr_from_metadata(&meta);
        let mode = self.authorizer.mode_after_write(creds, &attr);
        if mode == attr.mode {
            return Ok(());
        }
        file.set_permissions(std::fs::Permissions::from_mode(mode & MODE_FULL_MASK))
            .map_err(|error| Self::io_error_to_vfs(&error))
    }

    fn remove_cached_path(&self, path: &Path) -> Result<(), vfs::Error> {
        self.fsmap_write()?.remove_path(path);
        Ok(())
    }

    fn rename_cached_path(&self, from: &Path, to: &Path) -> Result<(), vfs::Error> {
        self.fsmap_write()?.rename_path(from, to)
    }

    fn ensure_name_allowed(name: &file::Name) -> Result<(), vfs::Error> {
        match name.as_str() {
            "." => Err(vfs::Error::InvalidArgument),
            ".." => Err(vfs::Error::Exist),
            _ => Ok(()),
        }
    }

    fn c_path(path: &Path) -> Result<CString, vfs::Error> {
        CString::new(path.as_os_str().as_bytes()).map_err(|_| vfs::Error::InvalidArgument)
    }

    /// Changes the mode of `path` without following a final symlink: a client
    /// owning a symlink to a file outside the export must not be able to chmod
    /// that file through it. A symlink's own mode takes no part in permission
    /// checks, so changing it is silently ignored, as in nfsd or nfs-ganesha.
    fn chmod(path: &Path, mode: u32) -> Result<(), vfs::Error> {
        let c_path = Self::c_path(path)?;
        // SAFETY: `c_path` is a valid NUL-terminated path.
        let result = unsafe {
            libc::fchmodat(
                libc::AT_FDCWD,
                c_path.as_ptr(),
                mode & MODE_FULL_MASK,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if result == 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        // Linux can't change a symlink's mode and fails with EOPNOTSUPP. glibc
        // may also report EOPNOTSUPP for other files when it has to emulate the
        // flag without /proc, so only ignore it for an actual symlink.
        if error.raw_os_error() == Some(libc::EOPNOTSUPP)
            && Self::metadata(path).ok().is_some_and(|meta| meta.file_type().is_symlink())
        {
            return Ok(());
        }
        Err(Self::io_error_to_vfs(&error))
    }

    /// Opens the regular file at `path` with `options`, without following a
    /// final symlink, blocking on a FIFO, or opening a device.
    fn open_regular(
        path: &Path,
        options: &mut std::fs::OpenOptions,
    ) -> Result<std::fs::File, vfs::Error> {
        let meta = Self::metadata(path)?;
        if meta.file_type().is_dir() {
            return Err(vfs::Error::IsDir);
        }
        if !meta.file_type().is_file() {
            return Err(vfs::Error::InvalidArgument);
        }
        let file = options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path).map_err(
            |error| match error.raw_os_error() {
                // With O_NOFOLLOW, ELOOP means the object is a symlink.
                Some(libc::ELOOP) => vfs::Error::InvalidArgument,
                _ => Self::io_error_to_vfs(&error),
            },
        )?;
        if !file.metadata().map_err(|error| Self::io_error_to_vfs(&error))?.is_file() {
            return Err(vfs::Error::InvalidArgument);
        }
        Ok(file)
    }

    fn io_error_to_vfs(error: &std::io::Error) -> vfs::Error {
        // `ErrorKind::{DirectoryNotEmpty, IsADirectory, NotADirectory}` are only available
        // since Rust 1.83, so the corresponding errnos are matched directly instead.
        match error.raw_os_error() {
            Some(libc::ENOTEMPTY) => return vfs::Error::NotEmpty,
            Some(libc::EISDIR) => return vfs::Error::IsDir,
            Some(libc::ENOTDIR) => return vfs::Error::NotDir,
            // `std::io::ErrorKind` collapses EPERM and EACCES into
            // `PermissionDenied`; NFS distinguishes NFS3ERR_PERM (not owner)
            // from NFS3ERR_ACCES (permission bits), so recover the distinction.
            Some(libc::EPERM) => return vfs::Error::Permission,
            Some(libc::EACCES) => return vfs::Error::Access,
            Some(libc::EOPNOTSUPP) => return vfs::Error::NotSupported,
            Some(libc::ENAMETOOLONG) => return vfs::Error::NameTooLong,
            Some(libc::EXDEV) => return vfs::Error::XDev,
            Some(libc::ENOSPC) => return vfs::Error::NoSpace,
            Some(libc::EDQUOT) => return vfs::Error::QuotaExceeded,
            Some(libc::EFBIG) => return vfs::Error::FileTooLarge,
            Some(libc::EROFS) => return vfs::Error::ReadOnlyFs,
            Some(libc::EMLINK) => return vfs::Error::TooManyLinks,
            Some(libc::ENXIO) => return vfs::Error::NXIO,
            Some(libc::ENODEV) => return vfs::Error::NoDev,
            _ => {}
        }

        match error.kind() {
            ErrorKind::NotFound => vfs::Error::NoEntry,
            ErrorKind::PermissionDenied => vfs::Error::Access,
            ErrorKind::AlreadyExists => vfs::Error::Exist,
            ErrorKind::InvalidInput | ErrorKind::InvalidData => vfs::Error::InvalidArgument,
            ErrorKind::WriteZero => vfs::Error::NoSpace,
            _ => vfs::Error::IO,
        }
    }

    fn time_from_unix(seconds: i64, nanos: i64) -> file::Time {
        file::Time {
            seconds: seconds.max(0).min(u32::MAX as i64) as u32,
            nanos: nanos.max(0).min(u32::MAX as i64) as u32,
        }
    }

    fn same_time(left: file::Time, right: file::Time) -> bool {
        left.seconds == right.seconds && left.nanos == right.nanos
    }

    fn attr_from_metadata(&self, meta: &Metadata) -> file::Attr {
        let file_type = meta.file_type();
        let file_type = if file_type.is_dir() {
            file::Type::Directory
        } else if file_type.is_symlink() {
            file::Type::Symlink
        } else if file_type.is_file() {
            file::Type::Regular
        } else if file_type.is_block_device() {
            file::Type::BlockDevice
        } else if file_type.is_char_device() {
            file::Type::CharacterDevice
        } else if file_type.is_fifo() {
            file::Type::Fifo
        } else if file_type.is_socket() {
            file::Type::Socket
        } else {
            file::Type::Regular
        };

        file::Attr {
            file_type,
            mode: meta.mode(),
            nlink: meta.nlink() as u32,
            uid: meta.uid(),
            gid: meta.gid(),
            size: meta.size(),
            used: meta.blocks().saturating_mul(512),
            device: file::Device {
                major: libc::major(meta.rdev()),
                minor: libc::minor(meta.rdev()),
            },
            fs_id: meta.dev() ^ self.fs_id_tag,
            file_id: meta.ino(),
            atime: Self::time_from_unix(meta.atime(), meta.atime_nsec()),
            mtime: Self::time_from_unix(meta.mtime(), meta.mtime_nsec()),
            ctime: Self::time_from_unix(meta.ctime(), meta.ctime_nsec()),
        }
    }

    fn wcc_attr_from_metadata(meta: &Metadata) -> file::WccAttr {
        file::WccAttr {
            size: meta.size(),
            mtime: Self::time_from_unix(meta.mtime(), meta.mtime_nsec()),
            ctime: Self::time_from_unix(meta.ctime(), meta.ctime_nsec()),
        }
    }

    fn metadata(path: &Path) -> Result<Metadata, vfs::Error> {
        std::fs::symlink_metadata(path).map_err(|error| Self::io_error_to_vfs(&error))
    }

    fn wcc_data(&self, path: &Path, before: Option<file::WccAttr>) -> vfs::WccData {
        vfs::WccData {
            before,
            after: std::fs::symlink_metadata(path).ok().map(|meta| self.attr_from_metadata(&meta)),
        }
    }

    fn validate_directory(attr: &file::Attr) -> Result<(), vfs::Error> {
        if matches!(attr.file_type, file::Type::Directory) {
            Ok(())
        } else {
            Err(vfs::Error::NotDir)
        }
    }

    fn validate_regular(attr: &file::Attr) -> Result<(), vfs::Error> {
        if matches!(attr.file_type, file::Type::Regular) {
            Ok(())
        } else {
            Err(vfs::Error::InvalidArgument)
        }
    }

    fn file_attr(&self, path: &Path) -> Option<file::Attr> {
        std::fs::symlink_metadata(path).ok().map(|meta| self.attr_from_metadata(&meta))
    }

    /// Stores an exclusive create verifier in the file's mtime (per RFC 1813 §3.3.8).
    fn store_exclusive_verifier(
        file: &std::fs::File,
        verifier: &[u8; NFS3_CREATEVERFSIZE],
    ) -> io::Result<()> {
        let sec = u32::from_be_bytes(verifier[0..4].try_into().unwrap());
        let nsec = u32::from_be_bytes(verifier[4..8].try_into().unwrap());
        let time = UNIX_EPOCH + Duration::new(u64::from(sec), nsec);
        let times = std::fs::FileTimes::new().set_modified(time);
        file.set_times(times)
    }

    /// Checks if an existing file's mtime matches the exclusive create verifier.
    fn check_exclusive_verifier(path: &Path, verifier: &[u8; NFS3_CREATEVERFSIZE]) -> bool {
        let Ok(meta) = std::fs::symlink_metadata(path) else { return false };
        let stored_sec = meta.mtime() as u32;
        let stored_nsec = meta.mtime_nsec() as u32;
        let expected_sec = u32::from_be_bytes(verifier[0..4].try_into().unwrap());
        let expected_nsec = u32::from_be_bytes(verifier[4..8].try_into().unwrap());
        stored_sec == expected_sec && stored_nsec == expected_nsec
    }

    /// Applies already-authorized attribute changes from `new_attr` to `path`.
    fn apply_set_attr(path: &Path, new_attr: &set_attr::NewAttr) -> Result<(), vfs::Error> {
        // Ownership goes first: on a non-directory the kernel clears
        // set-user/group-ID on chown, and an explicitly requested mode must win.
        if new_attr.uid.is_some() || new_attr.gid.is_some() {
            Self::lchown(path, new_attr.uid, new_attr.gid)?;
        }

        if let Some(mode) = new_attr.mode {
            Self::chmod(path, mode)?;
        }

        if let Some(size) = new_attr.size {
            let file = Self::open_regular(path, std::fs::OpenOptions::new().write(true))?;
            file.set_len(size).map_err(|error| Self::io_error_to_vfs(&error))?;
        }

        let needs_atime = !matches!(new_attr.atime, set_attr::SetTime::DontChange);
        let needs_mtime = !matches!(new_attr.mtime, set_attr::SetTime::DontChange);
        if needs_atime || needs_mtime {
            let timespec = |time: set_attr::SetTime| -> Result<libc::timespec, vfs::Error> {
                match time {
                    set_attr::SetTime::DontChange => {
                        Ok(libc::timespec { tv_sec: 0, tv_nsec: libc::UTIME_OMIT })
                    }
                    set_attr::SetTime::ToServer => {
                        Ok(libc::timespec { tv_sec: 0, tv_nsec: libc::UTIME_NOW })
                    }
                    set_attr::SetTime::ToClient(time) => {
                        if time.nanos > MAX_NANOS_IN_SEC {
                            return Err(vfs::Error::InvalidArgument);
                        }
                        Ok(libc::timespec {
                            tv_sec: time.seconds.into(),
                            tv_nsec: time.nanos.into(),
                        })
                    }
                }
            };
            let times = [timespec(new_attr.atime)?, timespec(new_attr.mtime)?];
            let path = Self::c_path(path)?;
            // SAFETY: `path` is NUL-terminated and `times` holds two timespecs.
            let result = unsafe {
                libc::utimensat(
                    libc::AT_FDCWD,
                    path.as_ptr(),
                    times.as_ptr(),
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            };
            if result != 0 {
                return Err(Self::io_error_to_vfs(&std::io::Error::last_os_error()));
            }
        }

        Ok(())
    }

    /// The path `..` of `dir_path` names: its parent, except at the export root,
    /// which is its own parent so that clients can't walk out of the export.
    fn dot_dot_path(&self, dir_path: &Path) -> Result<PathBuf, vfs::Error> {
        if dir_path == self.root {
            Ok(dir_path.to_path_buf())
        } else {
            dir_path.parent().map(PathBuf::from).ok_or(vfs::Error::BadFileHandle)
        }
    }

    /// Lists `dir_path` for READDIR(PLUS): `.` and `..` first (`std::fs::read_dir`
    /// never returns them), then the other entries sorted by name.
    fn list_directory_entries(
        &self,
        dir_path: &Path,
    ) -> Result<Vec<(file::Name, PathBuf, Metadata)>, vfs::Error> {
        let mut entries = Vec::new();
        let dot_dot = self.dot_dot_path(dir_path)?;
        for (name, path) in [(".", dir_path.to_path_buf()), ("..", dot_dot)] {
            let name = file::Name::new(name.to_owned()).map_err(|_| vfs::Error::InvalidArgument)?;
            let metadata = Self::metadata(&path)?;
            entries.push((name, path, metadata));
        }
        let listing = std::fs::read_dir(dir_path).map_err(|error| Self::io_error_to_vfs(&error))?;

        for item in listing {
            let item = item.map_err(|error| Self::io_error_to_vfs(&error))?;
            let file_name = item.file_name();
            let name = file::Name::new(file_name.to_string_lossy().into_owned())
                .map_err(|_| vfs::Error::InvalidArgument)?;
            let path = item.path();
            let metadata = item.metadata().map_err(|error| Self::io_error_to_vfs(&error))?;
            entries.push((name, path, metadata));
        }

        entries[2..].sort_by(|left, right| left.0.as_str().cmp(right.0.as_str()));
        Ok(entries)
    }
}
