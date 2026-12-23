use tokio::fs::OpenOptions;

use nfs_mamont::auth::Credential;
use nfs_mamont::vfs::{self, create, file, set_attr};

use crate::auth::{self, Access};

use super::{MirrorFS, DEFAULT_SET_ATTR};

impl create::Create for MirrorFS {
    async fn create(
        &self,
        args: create::Args,
        cred: &Credential,
    ) -> Result<create::Success, create::Fail> {
        if let Err(error) = Self::ensure_name_allowed(&args.object.name) {
            return Err(create::Fail {
                error,
                wcc_data: vfs::WccData { before: None, after: None },
            });
        }
        let dir = self
            .resolve_dir_for(cred, &args.object.dir, auth::Access::ModifyDir)
            .await
            .map_err(|err| create::Fail { error: err.error, wcc_data: err.wcc })?;
        let child_path = dir.child_path(&args.object.name);

        let (apply_attr, created) = match args.how {
            create::How::Unchecked(attr) => {
                // `attr.uid`/`attr.gid` only apply when creating a new file.
                // If the requested chown isn't allowed, don't call `create_new`
                // (which would leave an orphaned file on disk).
                if let Err(error) = self.check_create_chown(&dir, file::Type::Regular, &attr, cred)
                {
                    match Self::metadata(&child_path) {
                        // Already exists: UNCHECKED ignores uid/gid and only honors `size`.
                        Ok(_) => (set_attr::NewAttr { size: attr.size, ..DEFAULT_SET_ATTR }, false),
                        // Doesn't exist: would have to create it, so reject the disallowed chown.
                        Err(vfs::Error::NoEntry) => {
                            return Err(create::Fail { error, wcc_data: dir.wcc_data() });
                        }
                        Err(meta_err) => {
                            return Err(create::Fail { error: meta_err, wcc_data: dir.wcc_data() });
                        }
                    }
                } else {
                    // Use O_CREAT | O_EXCL (.create_new) rather than O_CREAT (.create)
                    // so an existing object is never opened or followed: it may be a
                    // symlink (including a dangling one or one pointing outside the
                    // export), a FIFO, or a device node.
                    match OpenOptions::new().write(true).create_new(true).open(&child_path).await {
                        Ok(_) => (attr, true),
                        Err(ref e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                            // In nfsd, for an existing object, UNCHECKED only honors truncation (`size`)
                            (set_attr::NewAttr { size: attr.size, ..DEFAULT_SET_ATTR }, false)
                        }
                        Err(error) => {
                            return Err(create::Fail {
                                error: Self::io_error_to_vfs(&error),
                                wcc_data: dir.wcc_data(),
                            });
                        }
                    }
                }
            }
            create::How::Guarded(attr) => {
                if let Err(error) = self.check_create_chown(&dir, file::Type::Regular, &attr, cred)
                {
                    return Err(create::Fail { error, wcc_data: dir.wcc_data() });
                }
                if let Err(error) =
                    OpenOptions::new().write(true).create_new(true).open(&child_path).await
                {
                    return Err(create::Fail {
                        error: Self::io_error_to_vfs(&error),
                        wcc_data: dir.wcc_data(),
                    });
                }
                (attr, true)
            }
            create::How::Exclusive(verifier) => {
                match OpenOptions::new().write(true).create_new(true).open(&child_path).await {
                    Ok(_) => {
                        Self::store_exclusive_verifier(&child_path, &verifier.0);
                        (DEFAULT_SET_ATTR, true)
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                        if !Self::check_exclusive_verifier(&child_path, &verifier.0) {
                            return Err(create::Fail {
                                error: vfs::Error::Exist,
                                wcc_data: dir.wcc_data(),
                            });
                        }
                        (DEFAULT_SET_ATTR, false)
                    }
                    Err(error) => {
                        return Err(create::Fail {
                            error: Self::io_error_to_vfs(&error),
                            wcc_data: dir.wcc_data(),
                        });
                    }
                }
            }
        };

        if created {
            let mut apply_attr = apply_attr;
            let default_gid = Self::new_object_owner(&self.credentials(cred), &dir.meta).1;
            self.strip_sgid_for_non_dir(cred, default_gid, &mut apply_attr);

            if let Err(error) = self.chown_to_caller(&dir.meta, &child_path, cred) {
                return Err(create::Fail { error, wcc_data: dir.wcc_data() });
            }
            if let Err(error) = Self::apply_set_attr(&child_path, &apply_attr) {
                return Err(create::Fail { error, wcc_data: dir.wcc_data() });
            }
        } else if apply_attr.size.is_some() {
            let meta = match Self::metadata(&child_path) {
                Ok(meta) => meta,
                Err(error) => {
                    return Err(create::Fail { error, wcc_data: dir.wcc_data() });
                }
            };
            if meta.file_type().is_dir() {
                return Err(create::Fail { error: vfs::Error::IsDir, wcc_data: dir.wcc_data() });
            }
            if !meta.file_type().is_file() {
                return Err(create::Fail {
                    error: vfs::Error::InvalidArgument,
                    wcc_data: dir.wcc_data(),
                });
            }
            if let Err(error) = self.check_access(cred, &meta, Access::Modify) {
                return Err(create::Fail { error, wcc_data: dir.wcc_data() });
            }
            if let Err(error) = Self::apply_set_attr(&child_path, &apply_attr) {
                return Err(create::Fail { error, wcc_data: dir.wcc_data() });
            }
            if let Err(error) = self.kill_suid(&child_path, cred) {
                return Err(create::Fail { error, wcc_data: dir.wcc_data() });
            }
        }

        let attr = match Self::metadata(&child_path) {
            Ok(meta) => self.attr_from_metadata(&meta),
            Err(error) => {
                return Err(create::Fail { error, wcc_data: dir.wcc_data() });
            }
        };
        let handle = match self.handle_for_path(&child_path).await {
            Ok(handle) => handle,
            Err(error) => {
                return Err(create::Fail { error, wcc_data: dir.wcc_data() });
            }
        };

        Ok(create::Success { file: Some(handle), attr: Some(attr), wcc_data: dir.wcc_data() })
    }
}
