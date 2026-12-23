use nfs_mamont::auth::Credential;
use nfs_mamont::vfs::{self, symlink};

use crate::auth;

use super::MirrorFS;

impl symlink::Symlink for MirrorFS {
    async fn symlink(
        &self,
        args: symlink::Args,
        cred: &Credential,
    ) -> Result<symlink::Success, symlink::Fail> {
        if let Err(error) = Self::ensure_name_allowed(&args.object.name) {
            return Err(symlink::Fail {
                error,
                dir_wcc: vfs::WccData { before: None, after: None },
            });
        }
        let dir = self
            .resolve_dir_for(cred, &args.object.dir, auth::Access::ModifyDir)
            .await
            .map_err(|err| symlink::Fail { error: err.error, dir_wcc: err.wcc })?;
        let link_path = dir.child_path(&args.object.name);

        match std::os::unix::fs::symlink(args.path.as_path(), &link_path) {
            Ok(()) => {}
            Err(error) => {
                return Err(symlink::Fail {
                    error: Self::io_error_to_vfs(&error),
                    dir_wcc: dir.wcc_data(),
                });
            }
        }
        if let Err(error) = self.chown_to_caller(&dir.meta, &link_path, cred) {
            return Err(symlink::Fail { error, dir_wcc: dir.wcc_data() });
        }

        let attr = match Self::metadata(&link_path) {
            Ok(meta) => self.attr_from_metadata(&meta),
            Err(error) => return Err(symlink::Fail { error, dir_wcc: dir.wcc_data() }),
        };
        let handle = match self.handle_for_path(&link_path).await {
            Ok(handle) => handle,
            Err(error) => return Err(symlink::Fail { error, dir_wcc: dir.wcc_data() }),
        };

        Ok(symlink::Success { file: Some(handle), attr: Some(attr), wcc_data: dir.wcc_data() })
    }
}
