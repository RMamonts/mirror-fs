use nfs_mamont::auth::Credential;
use nfs_mamont::vfs::{self, file, set_attr};

use crate::auth::Access;

use super::MirrorFS;

impl set_attr::SetAttr for MirrorFS {
    async fn set_attr(
        &self,
        args: set_attr::Args,
        cred: &Credential,
    ) -> Result<set_attr::Success, set_attr::Fail> {
        let path = match self.path_for_handle(&args.file).await {
            Ok(path) => path,
            Err(error) => {
                return Err(set_attr::Fail {
                    error,
                    wcc_data: vfs::WccData { before: None, after: None },
                });
            }
        };
        let meta = match Self::metadata(&path) {
            Ok(meta) => meta,
            Err(error) => {
                return Err(set_attr::Fail {
                    error,
                    wcc_data: vfs::WccData { before: None, after: None },
                });
            }
        };
        let before = Some(Self::wcc_attr_from_metadata(&meta));
        let current_attr = self.attr_from_metadata(&meta);

        let mut new_attr = args.new_attr;
        if let Err(error) = self.check_set_attr(&current_attr, &mut new_attr, cred) {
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

        if let Err(error) = self.apply_set_attr(&path, &new_attr, cred) {
            return Err(set_attr::Fail { error, wcc_data: self.wcc_data(&path, before) });
        }
        // An explicitly requested mode wins over dropping set-user/group-ID.
        if new_attr.size.is_some() && new_attr.mode.is_none() {
            if let Err(error) = self.kill_suid(&path, cred) {
                return Err(set_attr::Fail { error, wcc_data: self.wcc_data(&path, before) });
            }
        }

        Ok(set_attr::Success { wcc_data: self.wcc_data(&path, before) })
    }
}

impl MirrorFS {
    /// Permission and type checks for SETATTR, split by attribute:
    /// changing ownership, mode, or explicit times needs ownership (`EPERM`),
    /// changing size requires a regular file (`EISDIR`/`EINVAL`) and write
    /// permission (`EACCES`), and setting times to the server's clock needs
    /// either ownership or write permission. Drops `S_ISGID` from the new mode
    /// when the policy says so.
    fn check_set_attr(
        &self,
        attr: &file::Attr,
        new_attr: &mut set_attr::NewAttr,
        cred: &Credential,
    ) -> Result<(), vfs::Error> {
        let creds = self.credentials(cred);
        let owner = self.authorizer.owns(&creds, attr);
        let writable = self.authorizer.allows(&creds, attr, Access::Modify);
        let times = [new_attr.atime, new_attr.mtime];
        let explicit_time = times.iter().any(|t| matches!(t, set_attr::SetTime::ToClient(_)));
        let server_time = times.iter().any(|t| matches!(t, set_attr::SetTime::ToServer));

        if (new_attr.uid.is_some() || new_attr.gid.is_some())
            && !self.authorizer.chown_allows(&creds, attr, new_attr.uid, new_attr.gid)
        {
            return Err(vfs::Error::Permission);
        }
        if (new_attr.mode.is_some() || explicit_time) && !owner {
            return Err(vfs::Error::Permission);
        }
        if new_attr.size.is_some() {
            if matches!(attr.file_type, file::Type::Directory) {
                return Err(vfs::Error::IsDir);
            }
            if !matches!(attr.file_type, file::Type::Regular) {
                return Err(vfs::Error::InvalidArgument);
            }
            if !writable {
                return Err(vfs::Error::Access);
            }
        }
        if server_time && !owner && !writable {
            return Err(vfs::Error::Access);
        }
        if let Some(mode) = new_attr.mode {
            let gid = new_attr.gid.unwrap_or(attr.gid);
            new_attr.mode = Some(self.authorizer.chmod_mode(&creds, gid, mode));
        }
        Ok(())
    }
}
