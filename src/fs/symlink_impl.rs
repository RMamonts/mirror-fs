use nfs_mamont::auth::Credential;
use nfs_mamont::vfs::symlink;

use crate::auth;

use super::{MirrorFS, MirrorInner, OpError, EMPTY_WCC};

impl symlink::Symlink for MirrorFS {
    async fn symlink(
        &self,
        args: symlink::Args,
        cred: &Credential,
    ) -> Result<symlink::Success, symlink::Fail> {
        let creds = self.credentials(cred);
        self.run_blocking(move |inner| inner.symlink_sync(args, &creds)).await
    }
}

impl MirrorInner {
    fn symlink_sync(
        &self,
        args: symlink::Args,
        creds: &auth::Credentials,
    ) -> Result<symlink::Success, symlink::Fail> {
        if let Err(error) = Self::ensure_name_allowed(&args.object.name) {
            return Err(symlink::Fail { error, dir_wcc: EMPTY_WCC });
        }
        let dir = match self.resolve_dir_modify(creds, &args.object.dir) {
            Ok(dir) => dir,
            Err(OpError(error)) => return Err(symlink::Fail { error, dir_wcc: EMPTY_WCC }),
        };
        let before = dir.wcc_before();

        let do_symlink = || -> Result<symlink::Success, OpError> {
            let link_path = dir.path.join(args.object.name.as_str());
            std::os::unix::fs::symlink(args.path.as_path(), &link_path)?;
            self.chown_to_caller(&dir.meta, &link_path, creds)?;

            let link_meta = Self::metadata(&link_path)?;
            let attr = self.attr_from_metadata(&link_meta);
            let handle = self.handle_for_metadata(&link_path, &link_meta)?;

            Ok(symlink::Success {
                file: Some(handle),
                attr: Some(attr),
                wcc_data: self.wcc_data(&dir.path, before),
            })
        };

        do_symlink().map_err(|OpError(error)| symlink::Fail {
            error,
            dir_wcc: self.wcc_data(&dir.path, before),
        })
    }
}
