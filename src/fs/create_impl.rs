use std::fs::OpenOptions;

use nfs_mamont::auth::Credential;
use nfs_mamont::vfs::{self, create, file, set_attr};

use crate::auth::{self, Access};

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
        Self::ensure_name_allowed(&args.object.name)
            .map_err(|error| create::Fail { error, wcc_data: EMPTY_WCC })?;
        let dir = self
            .resolve_dir_for(creds, &args.object.dir, auth::Access::ModifyDir)
            .map_err(|err| create::Fail { error: err.error, wcc_data: err.wcc })?;

        let do_create = || -> Result<create::Success, OpError> {
            let child_path = dir.child_path(&args.object.name);

            let (apply_attr, created) = match args.how {
                create::How::Unchecked(attr) => {
                    // `attr.uid`/`attr.gid` only apply when creating a new file.
                    // If the requested chown isn't allowed, don't call `create_new`
                    // (which would leave an orphaned file on disk).
                    if let Err(error) =
                        self.check_create_chown(&dir, file::Type::Regular, &attr, creds)
                    {
                        match Self::metadata(&child_path) {
                            // Already exists: UNCHECKED ignores uid/gid and only honors `size`.
                            Ok(_) => {
                                (set_attr::NewAttr { size: attr.size, ..DEFAULT_SET_ATTR }, false)
                            }
                            // Doesn't exist: would have to create it, so reject the disallowed chown.
                            Err(vfs::Error::NoEntry) => return Err(error.into()),
                            Err(meta_err) => return Err(meta_err.into()),
                        }
                    } else {
                        // Use O_CREAT | O_EXCL (.create_new) rather than O_CREAT (.create)
                        // so an existing object is never opened or followed: it may be a
                        // symlink (including a dangling one or one pointing outside the
                        // export), a FIFO, or a device node.
                        match OpenOptions::new().write(true).create_new(true).open(&child_path) {
                            Ok(_) => (attr, true),
                            Err(ref e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                                // In nfsd, for an existing object, UNCHECKED only honors truncation (`size`)
                                (set_attr::NewAttr { size: attr.size, ..DEFAULT_SET_ATTR }, false)
                            }
                            Err(error) => return Err(error.into()),
                        }
                    }
                }
                create::How::Guarded(attr) => {
                    self.check_create_chown(&dir, file::Type::Regular, &attr, creds)?;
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

            if created {
                let mut apply_attr = apply_attr;
                let default_gid = Self::new_object_owner(creds, &dir.meta).1;
                self.strip_sgid_for_non_dir(creds, default_gid, &mut apply_attr);

                self.chown_to_caller(&dir.meta, &child_path, creds)?;
                Self::apply_set_attr(&child_path, &apply_attr)?;
            } else if apply_attr.size.is_some() {
                let meta = Self::metadata(&child_path)?;
                if meta.file_type().is_dir() {
                    return Err(vfs::Error::IsDir.into());
                }
                if !meta.file_type().is_file() {
                    return Err(vfs::Error::InvalidArgument.into());
                }
                self.check_access(creds, &meta, Access::Modify)?;
                Self::apply_set_attr(&child_path, &apply_attr)?;
                self.kill_suid(&child_path, creds)?;
            }

            let attr = self.attr_from_metadata(&Self::metadata(&child_path)?);
            let handle = self.handle_for_path(&child_path)?;

            Ok(create::Success { file: Some(handle), attr: Some(attr), wcc_data: dir.wcc_data() })
        };

        do_create().map_err(|OpError(error)| create::Fail { error, wcc_data: dir.wcc_data() })
    }
}
