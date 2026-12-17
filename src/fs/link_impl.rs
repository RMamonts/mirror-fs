use tokio::fs;

use nfs_mamont::auth::Credential;
use nfs_mamont::vfs::{self, file, link};

use crate::auth;

use super::MirrorFS;

impl link::Link for MirrorFS {
    async fn link(&self, args: link::Args, cred: &Credential) -> Result<link::Success, link::Fail> {
        if let Err(error) = Self::ensure_name_allowed(&args.link.name) {
            return Err(link::Fail {
                error,
                file_attr: None,
                dir_wcc: vfs::WccData { before: None, after: None },
            });
        }
        let dir = self
            .resolve_dir_for(cred, &args.link.dir, auth::Access::ModifyDir)
            .await
            .map_err(|err| link::Fail { error: err.error, file_attr: None, dir_wcc: err.wcc })?;

        let file_path = match self.path_for_handle(&args.file).await {
            Ok(path) => path,
            Err(error) => {
                return Err(link::Fail { error, file_attr: None, dir_wcc: dir.unchanged_wcc() });
            }
        };
        let file_attr = Self::file_attr(&file_path);
        if matches!(file_attr.as_ref().map(|attr| attr.file_type), Some(file::Type::Directory)) {
            return Err(link::Fail {
                error: vfs::Error::InvalidArgument,
                file_attr,
                dir_wcc: dir.unchanged_wcc(),
            });
        }

        let target_path = dir.child_path(&args.link.name);
        if let Err(error) = fs::hard_link(&file_path, &target_path).await {
            return Err(link::Fail {
                error: Self::io_error_to_vfs(&error),
                file_attr,
                dir_wcc: dir.wcc_data(),
            });
        }
        let _ = self.handle_for_path(&target_path).await;

        Ok(link::Success { file_attr: Self::file_attr(&file_path), dir_wcc: dir.wcc_data() })
    }
}
