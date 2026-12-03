use std::os::unix::fs::MetadataExt;

use nfs_mamont::auth::Credential;
use nfs_mamont::vfs::{self, rename};

use crate::auth;

use super::{MirrorFS, MirrorInner, OpError, EMPTY_WCC};

impl rename::Rename for MirrorFS {
    async fn rename(
        &self,
        args: rename::Args,
        cred: &Credential,
    ) -> Result<rename::Success, rename::Fail> {
        let creds = self.credentials(cred);
        self.run_blocking(move |inner| inner.rename_sync(args, &creds)).await
    }
}

impl MirrorInner {
    fn rename_sync(
        &self,
        args: rename::Args,
        creds: &auth::Credentials,
    ) -> Result<rename::Success, rename::Fail> {
        if matches!(args.from.name.as_str(), "." | "..")
            || matches!(args.to.name.as_str(), "." | "..")
        {
            return Err(rename::Fail {
                error: vfs::Error::InvalidArgument,
                from_dir_wcc: EMPTY_WCC,
                to_dir_wcc: EMPTY_WCC,
            });
        }
        let from_dir = match self.resolve_dir_modify(creds, &args.from.dir) {
            Ok(dir) => dir,
            Err(OpError(error)) => {
                return Err(rename::Fail { error, from_dir_wcc: EMPTY_WCC, to_dir_wcc: EMPTY_WCC });
            }
        };
        let to_dir = match self.resolve_dir_modify(creds, &args.to.dir) {
            Ok(dir) => dir,
            Err(OpError(error)) => {
                return Err(rename::Fail { error, from_dir_wcc: EMPTY_WCC, to_dir_wcc: EMPTY_WCC });
            }
        };

        let from_before = from_dir.wcc_before();
        let to_before = to_dir.wcc_before();
        let unchanged_wcc = || {
            (
                vfs::WccData { before: from_before, after: Some(from_dir.attr.clone()) },
                vfs::WccData { before: to_before, after: Some(to_dir.attr.clone()) },
            )
        };

        let from_path = from_dir.path.join(args.from.name.as_str());
        let to_path = to_dir.path.join(args.to.name.as_str());

        if from_path == to_path {
            let (from_dir_wcc, to_dir_wcc) = unchanged_wcc();
            return Ok(rename::Success { from_dir_wcc, to_dir_wcc });
        }

        let from_meta = match Self::metadata(&from_path) {
            Ok(meta) => meta,
            Err(error) => {
                let (from_dir_wcc, to_dir_wcc) = unchanged_wcc();
                return Err(rename::Fail { error, from_dir_wcc, to_dir_wcc });
            }
        };

        let live_wcc =
            || (self.wcc_data(&from_dir.path, from_before), self.wcc_data(&to_dir.path, to_before));

        let from_dir_meta = match Self::metadata(&from_dir.path) {
            Ok(meta) => meta,
            Err(error) => {
                let (from_dir_wcc, to_dir_wcc) = live_wcc();
                return Err(rename::Fail { error, from_dir_wcc, to_dir_wcc });
            }
        };
        if let Err(error) = self.check_sticky(creds, &from_dir_meta, from_meta.uid()) {
            let (from_dir_wcc, to_dir_wcc) = live_wcc();
            return Err(rename::Fail { error, from_dir_wcc, to_dir_wcc });
        }
        // Reparenting a directory modifies its `..` entry, which requires write
        // permission on the moved directory itself.
        if from_meta.is_dir() && from_dir.path != to_dir.path {
            if let Err(error) = self.check_access(creds, &from_meta, auth::Access::Modify) {
                let (from_dir_wcc, to_dir_wcc) = live_wcc();
                return Err(rename::Fail { error, from_dir_wcc, to_dir_wcc });
            }
        }

        if let Ok(target_meta) = Self::metadata(&to_path) {
            let to_dir_meta = match Self::metadata(&to_dir.path) {
                Ok(meta) => meta,
                Err(error) => {
                    let (from_dir_wcc, to_dir_wcc) = unchanged_wcc();
                    return Err(rename::Fail { error, from_dir_wcc, to_dir_wcc });
                }
            };
            if let Err(error) = self.check_sticky(creds, &to_dir_meta, target_meta.uid()) {
                let (from_dir_wcc, to_dir_wcc) = unchanged_wcc();
                return Err(rename::Fail { error, from_dir_wcc, to_dir_wcc });
            }
            if from_meta.is_dir() != target_meta.is_dir() {
                let (from_dir_wcc, to_dir_wcc) = unchanged_wcc();
                return Err(rename::Fail { error: vfs::Error::Exist, from_dir_wcc, to_dir_wcc });
            }
            if target_meta.is_dir() {
                if let Ok(mut iter) = std::fs::read_dir(&to_path) {
                    if iter.next().is_some() {
                        let (from_dir_wcc, to_dir_wcc) = unchanged_wcc();
                        return Err(rename::Fail {
                            error: vfs::Error::Exist,
                            from_dir_wcc,
                            to_dir_wcc,
                        });
                    }
                }
            }
            self.remove_cached_path(&to_path);
        }

        if let Err(error) = std::fs::rename(&from_path, &to_path) {
            let (from_dir_wcc, to_dir_wcc) = live_wcc();
            return Err(rename::Fail {
                error: Self::io_error_to_vfs(&error),
                from_dir_wcc,
                to_dir_wcc,
            });
        }

        if let Err(error) = self.rename_cached_path(&from_path, &to_path) {
            let (from_dir_wcc, to_dir_wcc) = live_wcc();
            return Err(rename::Fail { error, from_dir_wcc, to_dir_wcc });
        }

        let (from_dir_wcc, to_dir_wcc) = live_wcc();
        Ok(rename::Success { from_dir_wcc, to_dir_wcc })
    }
}
