use std::os::unix::fs::MetadataExt;

use tokio::fs;

use nfs_mamont::auth::Credential;
use nfs_mamont::vfs::{self, file, mk_dir};

use crate::auth;

use super::MirrorFS;

impl mk_dir::MkDir for MirrorFS {
    async fn mk_dir(
        &self,
        args: mk_dir::Args,
        cred: &Credential,
    ) -> Result<mk_dir::Success, mk_dir::Fail> {
        if let Err(error) = Self::ensure_name_allowed(&args.object.name) {
            return Err(mk_dir::Fail {
                error,
                dir_wcc: vfs::WccData { before: None, after: None },
            });
        }
        let dir = self
            .resolve_dir_for(cred, &args.object.dir, auth::Access::ModifyDir)
            .await
            .map_err(|err| mk_dir::Fail { error: err.error, dir_wcc: err.wcc })?;
        let child_path = dir.child_path(&args.object.name);
        if let Err(error) = self.check_create_chown(&dir, file::Type::Directory, &args.attr, cred) {
            return Err(mk_dir::Fail { error, dir_wcc: dir.wcc_data() });
        }
        if let Err(error) = fs::create_dir(&child_path).await {
            return Err(mk_dir::Fail {
                error: Self::io_error_to_vfs(&error),
                dir_wcc: dir.wcc_data(),
            });
        }
        if let Err(error) = self.chown_to_caller(&dir.meta, &child_path, cred) {
            return Err(mk_dir::Fail { error, dir_wcc: dir.wcc_data() });
        }
        // A directory created inside a set-group-ID directory inherits the
        // set-group-ID bit; keep it when applying the requested mode, which would otherwise clear it.
        let mut new_attr = args.attr;
        if let Some(mode) = new_attr.mode {
            if dir.meta.mode() & libc::S_ISGID != 0 {
                new_attr.mode = Some(mode | libc::S_ISGID);
            }
        }
        if let Err(error) = Self::apply_set_attr(&child_path, &new_attr) {
            return Err(mk_dir::Fail { error, dir_wcc: dir.wcc_data() });
        }
        let attr = match Self::metadata(&child_path) {
            Ok(meta) => self.attr_from_metadata(&meta),
            Err(error) => return Err(mk_dir::Fail { error, dir_wcc: dir.wcc_data() }),
        };
        let handle = match self.handle_for_path(&child_path).await {
            Ok(handle) => handle,
            Err(error) => return Err(mk_dir::Fail { error, dir_wcc: dir.wcc_data() }),
        };

        Ok(mk_dir::Success { file: Some(handle), attr: Some(attr), wcc_data: dir.wcc_data() })
    }
}
