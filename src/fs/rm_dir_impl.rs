use std::os::unix::fs::MetadataExt;

use nfs_mamont::auth::Credential;
use nfs_mamont::vfs::{self, rm_dir};

use crate::auth;

use super::{MirrorFS, MirrorInner, OpError, EMPTY_WCC};

impl rm_dir::RmDir for MirrorFS {
    async fn rm_dir(
        &self,
        args: rm_dir::Args,
        cred: &Credential,
    ) -> Result<rm_dir::Success, rm_dir::Fail> {
        let creds = self.credentials(cred);
        self.run_blocking(move |inner| inner.rm_dir_sync(args, &creds)).await
    }
}

impl MirrorInner {
    fn rm_dir_sync(
        &self,
        args: rm_dir::Args,
        creds: &auth::Credentials,
    ) -> Result<rm_dir::Success, rm_dir::Fail> {
        if matches!(args.object.name.as_str(), "." | "..") {
            return Err(rm_dir::Fail { error: vfs::Error::InvalidArgument, dir_wcc: EMPTY_WCC });
        }
        let dir = match self.resolve_dir_modify(creds, &args.object.dir) {
            Ok(dir) => dir,
            Err(OpError(error)) => return Err(rm_dir::Fail { error, dir_wcc: EMPTY_WCC }),
        };
        let before = dir.wcc_before();

        let do_rm_dir = || -> Result<rm_dir::Success, OpError> {
            let child_path = dir.path.join(args.object.name.as_str());
            let child_meta = Self::metadata(&child_path)?;
            if !child_meta.is_dir() {
                return Err(vfs::Error::NotDir.into());
            }

            let dir_meta = Self::metadata(&dir.path)?;
            self.check_sticky(creds, &dir_meta, child_meta.uid())?;

            std::fs::remove_dir(&child_path)?;
            self.remove_cached_path(&child_path);

            Ok(rm_dir::Success { wcc_data: self.wcc_data(&dir.path, before) })
        };

        do_rm_dir().map_err(|OpError(error)| rm_dir::Fail {
            error,
            dir_wcc: self.wcc_data(&dir.path, before),
        })
    }
}
