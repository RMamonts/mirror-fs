use std::os::unix::fs::MetadataExt;

use nfs_mamont::auth::Credential;
use nfs_mamont::vfs::{self, remove};

use crate::auth;

use super::{MirrorFS, MirrorInner, OpError, EMPTY_WCC};

impl remove::Remove for MirrorFS {
    async fn remove(
        &self,
        args: remove::Args,
        cred: &Credential,
    ) -> Result<remove::Success, remove::Fail> {
        let creds = self.credentials(cred);
        self.run_blocking(move |inner| inner.remove_sync(args, &creds)).await
    }
}

impl MirrorInner {
    fn remove_sync(
        &self,
        args: remove::Args,
        creds: &auth::Credentials,
    ) -> Result<remove::Success, remove::Fail> {
        if let Err(error) = Self::ensure_name_allowed(&args.object.name) {
            return Err(remove::Fail { error, dir_wcc: EMPTY_WCC });
        }
        let dir = match self.resolve_dir_modify(creds, &args.object.dir) {
            Ok(dir) => dir,
            Err(OpError(error)) => return Err(remove::Fail { error, dir_wcc: EMPTY_WCC }),
        };
        let before = dir.wcc_before();

        let do_remove = || -> Result<remove::Success, OpError> {
            let child_path = dir.path.join(args.object.name.as_str());
            let child_meta = Self::metadata(&child_path)?;
            if child_meta.is_dir() {
                return Err(vfs::Error::IsDir.into());
            }

            let dir_meta = Self::metadata(&dir.path)?;
            self.check_sticky(creds, &dir_meta, child_meta.uid())?;

            std::fs::remove_file(&child_path)?;
            self.remove_cached_path(&child_path);

            Ok(remove::Success { wcc_data: self.wcc_data(&dir.path, before) })
        };

        do_remove().map_err(|OpError(error)| remove::Fail {
            error,
            dir_wcc: self.wcc_data(&dir.path, before),
        })
    }
}
