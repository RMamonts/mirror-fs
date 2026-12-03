use nfs_mamont::auth::Credential;
use nfs_mamont::vfs::{self, file, set_attr};

use crate::auth::{self, Access};

use super::{MirrorFS, MirrorInner, OpError, EMPTY_WCC};

impl set_attr::SetAttr for MirrorFS {
    async fn set_attr(
        &self,
        args: set_attr::Args,
        cred: &Credential,
    ) -> Result<set_attr::Success, set_attr::Fail> {
        let creds = self.credentials(cred);
        self.run_blocking(move |inner| inner.set_attr_sync(args, &creds)).await
    }
}

impl MirrorInner {
    fn set_attr_sync(
        &self,
        args: set_attr::Args,
        creds: &auth::Credentials,
    ) -> Result<set_attr::Success, set_attr::Fail> {
        let path = match self.path_for_handle(&args.file) {
            Ok(path) => path,
            Err(error) => return Err(set_attr::Fail { error, wcc_data: EMPTY_WCC }),
        };
        let meta = match Self::metadata(&path) {
            Ok(meta) => meta,
            Err(error) => return Err(set_attr::Fail { error, wcc_data: EMPTY_WCC }),
        };
        let before = Some(Self::wcc_attr_from_metadata(&meta));
        let current_attr = self.attr_from_metadata(&meta);

        let mut new_attr = args.new_attr;
        if let Err(error) = self.check_set_attr(&current_attr, &mut new_attr, creds) {
            return Err(set_attr::Fail {
                error,
                wcc_data: vfs::WccData { before, after: Some(current_attr) },
            });
        }

        if let Some(guard) = args.guard {
            if !Self::same_time(current_attr.ctime, guard.ctime) {
                return Err(set_attr::Fail {
                    error: vfs::Error::NotSync,
                    wcc_data: vfs::WccData { before, after: Some(current_attr) },
                });
            }
        }

        let do_set_attr = || -> Result<set_attr::Success, OpError> {
            self.apply_set_attr(&path, &new_attr, creds)?;
            // An explicitly requested mode wins over dropping set-user/group-ID.
            if new_attr.size.is_some() && new_attr.mode.is_none() {
                self.kill_suid(&path, &current_attr, creds)?;
            }
            Ok(set_attr::Success { wcc_data: self.wcc_data(&path, before) })
        };

        do_set_attr().map_err(|OpError(error)| set_attr::Fail {
            error,
            wcc_data: self.wcc_data(&path, before),
        })
    }

    /// Permission checks for SETATTR, split by attribute (Linux `setattr_prepare()`):
    /// changing the mode or setting explicit times needs ownership (`EPERM`),
    /// changing the size needs write permission (`EACCES`), and setting times to
    /// the server's clock needs either. Ownership changes are checked by
    /// [`MirrorInner::apply_set_attr`]. Drops `S_ISGID` from the new mode when the
    /// policy says so.
    fn check_set_attr(
        &self,
        attr: &file::Attr,
        new_attr: &mut set_attr::NewAttr,
        creds: &auth::Credentials,
    ) -> Result<(), vfs::Error> {
        let owner = self.authorizer.owns(creds, attr);
        let writable = self.authorizer.allows(creds, attr, Access::Modify);
        let times = [new_attr.atime, new_attr.mtime];
        let explicit_time = times.iter().any(|t| matches!(t, set_attr::SetTime::ToClient(_)));
        let server_time = times.iter().any(|t| matches!(t, set_attr::SetTime::ToServer));

        if (new_attr.mode.is_some() || explicit_time) && !owner {
            return Err(vfs::Error::Permission);
        }
        if (new_attr.size.is_some() || server_time && !owner) && !writable {
            return Err(vfs::Error::Access);
        }
        if let Some(mode) = new_attr.mode {
            let gid = new_attr.gid.unwrap_or(attr.gid);
            new_attr.mode = Some(self.authorizer.chmod_mode(creds, gid, mode));
        }
        Ok(())
    }
}
