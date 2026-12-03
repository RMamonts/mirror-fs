use nfs_mamont::auth::Credential;
use nfs_mamont::vfs::{self, file, link};

use crate::auth;

use super::{MirrorFS, MirrorInner, OpError, EMPTY_WCC};

impl link::Link for MirrorFS {
    async fn link(&self, args: link::Args, cred: &Credential) -> Result<link::Success, link::Fail> {
        let creds = self.credentials(cred);
        self.run_blocking(move |inner| inner.link_sync(args, &creds)).await
    }
}

impl MirrorInner {
    fn link_sync(
        &self,
        args: link::Args,
        creds: &auth::Credentials,
    ) -> Result<link::Success, link::Fail> {
        if let Err(error) = Self::ensure_name_allowed(&args.link.name) {
            return Err(link::Fail { error, file_attr: None, dir_wcc: EMPTY_WCC });
        }
        let dir = match self.resolve_dir_modify(creds, &args.link.dir) {
            Ok(dir) => dir,
            Err(OpError(error)) => {
                return Err(link::Fail { error, file_attr: None, dir_wcc: EMPTY_WCC });
            }
        };

        let file_path = match self.path_for_handle(&args.file) {
            Ok(path) => path,
            Err(error) => {
                return Err(link::Fail { error, file_attr: None, dir_wcc: EMPTY_WCC });
            }
        };
        let file_attr = self.file_attr(&file_path);
        if matches!(file_attr.as_ref().map(|attr| attr.file_type), Some(file::Type::Directory)) {
            return Err(link::Fail {
                error: vfs::Error::InvalidArgument,
                file_attr,
                dir_wcc: EMPTY_WCC,
            });
        }

        let before = dir.wcc_before();
        let target_path = dir.path.join(args.link.name.as_str());
        if let Err(error) = std::fs::hard_link(&file_path, &target_path) {
            return Err(link::Fail {
                error: Self::io_error_to_vfs(&error),
                file_attr,
                dir_wcc: self.wcc_data(&dir.path, before),
            });
        }
        let _ = self.handle_for_path(&target_path);

        Ok(link::Success {
            file_attr: self.file_attr(&file_path),
            dir_wcc: self.wcc_data(&dir.path, before),
        })
    }
}
