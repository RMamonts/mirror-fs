use nfs_mamont::auth::Credential;
use nfs_mamont::vfs::{self, file, link};

use crate::auth;

use super::{MirrorFS, MirrorInner, EMPTY_WCC};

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
        Self::ensure_name_allowed(&args.link.name).map_err(|error| link::Fail {
            error,
            file_attr: None,
            dir_wcc: EMPTY_WCC,
        })?;
        let dir = self.resolve_dir_modify(creds, &args.link.dir).map_err(|error| link::Fail {
            error,
            file_attr: None,
            dir_wcc: EMPTY_WCC,
        })?;
        let file = self.resolve(&args.file).map_err(|error| link::Fail {
            error,
            file_attr: None,
            dir_wcc: EMPTY_WCC,
        })?;
        if matches!(file.attr.file_type, file::Type::Directory) {
            return Err(link::Fail {
                error: vfs::Error::InvalidArgument,
                file_attr: Some(file.attr),
                dir_wcc: EMPTY_WCC,
            });
        }

        let before = dir.wcc_before();
        let target_path = dir.path.join(args.link.name.as_str());
        std::fs::hard_link(&file.path, &target_path).map_err(|error| link::Fail {
            error: Self::io_error_to_vfs(&error),
            file_attr: Some(file.attr),
            dir_wcc: self.wcc_data(&dir.path, before),
        })?;
        let _ = self.handle_for_metadata(&target_path, &file.meta);

        Ok(link::Success {
            file_attr: self.file_attr(&file.path),
            dir_wcc: self.wcc_data(&dir.path, before),
        })
    }
}
