use tokio::fs;

use nfs_mamont::auth::Credential;
use nfs_mamont::vfs::{self, remove};

use std::os::unix::fs::MetadataExt;

use crate::auth;

use super::MirrorFS;

impl remove::Remove for MirrorFS {
    async fn remove(
        &self,
        args: remove::Args,
        cred: &Credential,
    ) -> Result<remove::Success, remove::Fail> {
        if let Err(error) = Self::ensure_name_allowed(&args.object.name) {
            return Err(remove::Fail {
                error,
                dir_wcc: vfs::WccData { before: None, after: None },
            });
        }
        let dir = self
            .resolve_dir_for(cred, &args.object.dir, auth::Access::ModifyDir)
            .await
            .map_err(|err| remove::Fail { error: err.error, dir_wcc: err.wcc })?;
        let child_path = dir.child_path(&args.object.name);
        let child_meta = match Self::metadata(&child_path) {
            Ok(meta) => meta,
            Err(error) => return Err(remove::Fail { error, dir_wcc: dir.unchanged_wcc() }),
        };
        if child_meta.is_dir() {
            return Err(remove::Fail { error: vfs::Error::IsDir, dir_wcc: dir.unchanged_wcc() });
        }

        if let Err(error) = self.check_sticky(cred, &dir.meta, child_meta.uid()).await {
            return Err(remove::Fail { error, dir_wcc: dir.unchanged_wcc() });
        }

        if let Err(error) = fs::remove_file(&child_path).await {
            return Err(remove::Fail {
                error: Self::io_error_to_vfs(&error),
                dir_wcc: dir.wcc_data(),
            });
        }
        self.remove_cached_path(&child_path).await;

        Ok(remove::Success { wcc_data: dir.wcc_data() })
    }
}
