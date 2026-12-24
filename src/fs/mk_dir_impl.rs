use std::os::unix::fs::MetadataExt;

use nfs_mamont::auth::Credential;
use nfs_mamont::vfs::{file, mk_dir};

use crate::auth;

use super::{MirrorFS, MirrorInner, OpError, EMPTY_WCC};

impl mk_dir::MkDir for MirrorFS {
    async fn mk_dir(
        &self,
        args: mk_dir::Args,
        cred: &Credential,
    ) -> Result<mk_dir::Success, mk_dir::Fail> {
        let creds = self.credentials(cred);
        self.run_blocking(move |inner| inner.mk_dir_sync(args, &creds)).await
    }
}

impl MirrorInner {
    fn mk_dir_sync(
        &self,
        args: mk_dir::Args,
        creds: &auth::Credentials,
    ) -> Result<mk_dir::Success, mk_dir::Fail> {
        Self::ensure_name_allowed(&args.object.name)
            .map_err(|error| mk_dir::Fail { error, dir_wcc: EMPTY_WCC })?;
        let dir = self
            .resolve_dir_for(creds, &args.object.dir, auth::Access::ModifyDir)
            .map_err(|err| mk_dir::Fail { error: err.error, dir_wcc: err.wcc })?;

        let do_mk_dir = || -> Result<mk_dir::Success, OpError> {
            let child_path = dir.child_path(&args.object.name);
            self.check_create_chown(&dir, file::Type::Directory, &args.attr, creds)?;
            std::fs::create_dir(&child_path)?;
            self.chown_to_caller(&dir.meta, &child_path, creds)?;
            // A directory created inside a set-group-ID directory inherits the
            // set-group-ID bit; keep it when applying the requested mode, which would otherwise clear it.
            let mut new_attr = args.attr;
            if let Some(mode) = new_attr.mode {
                if dir.meta.mode() & libc::S_ISGID != 0 {
                    new_attr.mode = Some(mode | libc::S_ISGID);
                }
            }
            Self::apply_set_attr(&child_path, &new_attr)?;
            let attr = self.attr_from_metadata(&Self::metadata(&child_path)?);
            let handle = self.handle_for_path(&child_path)?;

            Ok(mk_dir::Success { file: Some(handle), attr: Some(attr), wcc_data: dir.wcc_data() })
        };

        do_mk_dir().map_err(|OpError(error)| mk_dir::Fail { error, dir_wcc: dir.wcc_data() })
    }
}
