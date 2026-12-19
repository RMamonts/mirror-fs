use nfs_mamont::auth::Credential;
use nfs_mamont::vfs::{self, rm_dir};

use std::os::unix::fs::MetadataExt;

use crate::auth;

use super::MirrorFS;

impl rm_dir::RmDir for MirrorFS {
    async fn rm_dir(
        &self,
        args: rm_dir::Args,
        cred: &Credential,
    ) -> Result<rm_dir::Success, rm_dir::Fail> {
        if args.object.name.as_str() == "." {
            return Err(rm_dir::Fail {
                error: vfs::Error::InvalidArgument,
                dir_wcc: vfs::WccData { before: None, after: None },
            });
        }
        if args.object.name.as_str() == ".." {
            return Err(rm_dir::Fail {
                error: vfs::Error::InvalidArgument,
                dir_wcc: vfs::WccData { before: None, after: None },
            });
        }
        let dir = self
            .resolve_dir_for(cred, &args.object.dir, auth::Access::ModifyDir)
            .await
            .map_err(|err| rm_dir::Fail { error: err.error, dir_wcc: err.wcc })?;
        let child_path = dir.child_path(&args.object.name);
        let child_meta = match Self::metadata(&child_path) {
            Ok(meta) => meta,
            Err(error) => return Err(rm_dir::Fail { error, dir_wcc: dir.wcc_data() }),
        };
        if !child_meta.is_dir() {
            return Err(rm_dir::Fail { error: vfs::Error::NotDir, dir_wcc: dir.wcc_data() });
        }

        if let Err(error) = self.check_sticky(cred, &dir.meta, child_meta.uid()).await {
            return Err(rm_dir::Fail { error, dir_wcc: dir.wcc_data() });
        }

        match std::fs::remove_dir(&child_path) {
            Ok(()) => {
                self.remove_cached_path(&child_path).await;
                Ok(rm_dir::Success { wcc_data: dir.wcc_data() })
            }
            Err(error) => {
                Err(rm_dir::Fail { error: Self::io_error_to_vfs(&error), dir_wcc: dir.wcc_data() })
            }
        }
    }
}
