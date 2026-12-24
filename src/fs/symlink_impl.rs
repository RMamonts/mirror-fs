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
        Self::ensure_name_allowed(&args.object.name)
            .map_err(|error| symlink::Fail { error, dir_wcc: EMPTY_WCC })?;
        let dir = self
            .resolve_dir_for(creds, &args.object.dir, auth::Access::ModifyDir)
            .map_err(|err| symlink::Fail { error: err.error, dir_wcc: err.wcc })?;

        let do_symlink = || -> Result<symlink::Success, OpError> {
            let link_path = dir.child_path(&args.object.name);
            std::os::unix::fs::symlink(args.path.as_path(), &link_path)?;
            self.chown_to_caller(&dir.meta, &link_path, creds)?;

            let attr = self.attr_from_metadata(&Self::metadata(&link_path)?);
            let handle = self.handle_for_path(&link_path)?;

            Ok(symlink::Success { file: Some(handle), attr: Some(attr), wcc_data: dir.wcc_data() })
        };

        do_symlink().map_err(|OpError(error)| symlink::Fail { error, dir_wcc: dir.wcc_data() })
    }
}
