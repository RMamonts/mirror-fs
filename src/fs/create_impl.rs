use std::fs::OpenOptions;
use std::os::unix::fs::MetadataExt;

use nfs_mamont::auth::Credential;
use nfs_mamont::vfs::{self, create};

use crate::auth;

use super::{MirrorFS, MirrorInner, OpError, DEFAULT_SET_ATTR, EMPTY_WCC};

impl create::Create for MirrorFS {
    async fn create(
        &self,
        args: create::Args,
        cred: &Credential,
    ) -> Result<create::Success, create::Fail> {
        let creds = self.credentials(cred);
        self.run_blocking(move |inner| inner.create_sync(args, &creds)).await
    }
}

impl MirrorInner {
    fn create_sync(
        &self,
        args: create::Args,
        creds: &auth::Credentials,
    ) -> Result<create::Success, create::Fail> {
        if let Err(error) = Self::ensure_name_allowed(&args.object.name) {
            return Err(create::Fail { error, wcc_data: EMPTY_WCC });
        }
        let dir = match self.resolve_dir_modify(creds, &args.object.dir) {
            Ok(dir) => dir,
            Err(OpError(error)) => return Err(create::Fail { error, wcc_data: EMPTY_WCC }),
        };
        let before = dir.wcc_before();

        let do_create = || -> Result<create::Success, OpError> {
            Self::validate_directory(&dir.attr)?;

            let child_path = dir.path.join(args.object.name.as_str());
            let existed = std::fs::symlink_metadata(&child_path).is_ok();

            let (mut apply_attr, created) = match args.how {
                create::How::Unchecked(attr) => {
                    // An existing object is never opened: it may be a symlink (to a
                    // file outside the export), a FIFO or a device node. O_EXCL
                    // also refuses to create the target of a dangling symlink.
                    let created = !existed
                        && match OpenOptions::new().write(true).create_new(true).open(&child_path) {
                            Ok(_) => true,
                            // Created concurrently since the check above.
                            Err(ref e) if e.kind() == std::io::ErrorKind::AlreadyExists => false,
                            Err(error) => return Err(error.into()),
                        };
                    (attr, created)
                }
                create::How::Guarded(attr) => {
                    if existed {
                        return Err(vfs::Error::Exist.into());
                    }
                    OpenOptions::new().write(true).create_new(true).open(&child_path)?;
                    (attr, true)
                }
                create::How::Exclusive(verifier) => {
                    match OpenOptions::new().write(true).create_new(true).open(&child_path) {
                        Ok(_) => {
                            Self::store_exclusive_verifier(&child_path, &verifier.0);
                            (DEFAULT_SET_ATTR, true)
                        }
                        Err(ref e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                            if !Self::check_exclusive_verifier(&child_path, &verifier.0) {
                                return Err(vfs::Error::Exist.into());
                            }
                            (DEFAULT_SET_ATTR, false)
                        }
                        Err(error) => return Err(error.into()),
                    }
                }
            };

            if apply_attr.mode.is_some() {
                let default_gid = if created {
                    Self::new_object_owner(creds, &dir.meta).1
                } else {
                    Self::metadata(&child_path)?.gid()
                };
                self.strip_sgid_for_non_dir(creds, default_gid, &mut apply_attr);
            }

            if created {
                self.chown_to_caller(&dir.meta, &child_path, creds)?;
            }
            self.apply_set_attr(&child_path, &apply_attr, creds)?;

            let child_meta = Self::metadata(&child_path)?;
            let attr = self.attr_from_metadata(&child_meta);
            let handle = self.handle_for_metadata(&child_path, &child_meta)?;

            Ok(create::Success {
                file: Some(handle),
                attr: Some(attr),
                wcc_data: self.wcc_data(&dir.path, before),
            })
        };

        do_create().map_err(|OpError(error)| create::Fail {
            error,
            wcc_data: self.wcc_data(&dir.path, before),
        })
    }
}
