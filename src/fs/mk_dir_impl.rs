use std::os::linux::fs::MetadataExt;

use nfs_mamont::auth::Credential;
use nfs_mamont::vfs::mk_dir;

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
        if let Err(error) = Self::ensure_name_allowed(&args.object.name) {
            return Err(mk_dir::Fail { error, dir_wcc: EMPTY_WCC });
        }
        let dir = match self.resolve_dir_modify(creds, &args.object.dir) {
            Ok(dir) => dir,
            Err(OpError(error)) => return Err(mk_dir::Fail { error, dir_wcc: EMPTY_WCC }),
        };
        let before = dir.wcc_before();

        let do_mk_dir = || -> Result<mk_dir::Success, OpError> {
            let child_path = dir.path.join(args.object.name.as_str());
            std::fs::create_dir(&child_path)?;
            self.chown_to_caller(&dir.meta, &child_path, creds)?;
            // A directory created inside a set-group-ID directory inherits the
            // set-group-ID bit (Linux `inode_init_owner()`); keep it when applying
            // the requested mode, which would otherwise clear it.
            let mut new_attr = args.attr;
            if let Some(mode) = new_attr.mode {
                if dir.meta.st_mode() & 0o2000 != 0 {
                    new_attr.mode = Some(mode | 0o2000);
                }
            }
            self.apply_set_attr(&child_path, &new_attr, creds)?;
            let child_meta = Self::metadata(&child_path)?;
            let attr = self.attr_from_metadata(&child_meta);
            let handle = self.handle_for_metadata(&child_path, &child_meta)?;

            Ok(mk_dir::Success {
                file: Some(handle),
                attr: Some(attr),
                wcc_data: self.wcc_data(&dir.path, before),
            })
        };

        do_mk_dir().map_err(|OpError(error)| mk_dir::Fail {
            error,
            dir_wcc: self.wcc_data(&dir.path, before),
        })
    }
}
