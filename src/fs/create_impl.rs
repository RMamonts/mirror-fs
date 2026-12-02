use std::os::unix::fs::MetadataExt;

use tokio::fs::OpenOptions;

use nfs_mamont::auth::Credential;
use nfs_mamont::vfs::{self, create};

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
        if let Err(error) = self.require_dir_modify(cred, &args.object.dir).await {
            return Err(create::Fail {
                error,
                wcc_data: vfs::WccData { before: None, after: None },
            });
        }

        let dir_path = match self.path_for_handle(&args.object.dir).await {
            Ok(path) => path,
            Err(error) => {
                return Err(create::Fail {
                    error,
                    wcc_data: vfs::WccData { before: None, after: None },
                });
            }
        };
        let dir_meta = match Self::metadata(&dir_path) {
            Ok(meta) => meta,
            Err(error) => {
                return Err(create::Fail {
                    error,
                    wcc_data: vfs::WccData { before: None, after: None },
                });
            }
        };
        let before = Some(Self::wcc_attr_from_metadata(&dir_meta));
        let dir_attr = Self::attr_from_metadata(&dir_meta);
        if let Err(error) = Self::validate_directory(&dir_attr) {
            return Err(create::Fail { error, wcc_data: Self::wcc_data(&dir_path, before) });
        }

        let mut child_path = dir_path.clone();
        child_path.push(args.object.name.as_str());
        let existed = std::fs::symlink_metadata(&child_path).is_ok();

        let (mut apply_attr, created) = match args.how {
            create::How::Unchecked(attr) => {
                // An existing object is never opened: it may be a symlink (to a
                // file outside the export), a FIFO or a device node. O_EXCL
                // also refuses to create the target of a dangling symlink.
                let created = !existed
                    && match OpenOptions::new().write(true).create_new(true).open(&child_path).await
                    {
                        Ok(_) => true,
                        // Created concurrently since the check above.
                        Err(ref e) if e.kind() == std::io::ErrorKind::AlreadyExists => false,
                        Err(error) => {
                            return Err(create::Fail {
                                error: Self::io_error_to_vfs(&error),
                                wcc_data: Self::wcc_data(&dir_path, before),
                            });
                        }
                    };
                (attr, created)
            }
            create::How::Guarded(attr) => {
                if existed {
                    return Err(create::Fail {
                        error: vfs::Error::Exist,
                        wcc_data: Self::wcc_data(&dir_path, before),
                    });
                }
                if let Err(error) =
                    OpenOptions::new().write(true).create_new(true).open(&child_path).await
                {
                    return Err(create::Fail {
                        error: Self::io_error_to_vfs(&error),
                        wcc_data: Self::wcc_data(&dir_path, before),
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
                                wcc_data: Self::wcc_data(&dir_path, before),
                            });
                        }
                        (DEFAULT_SET_ATTR, false)
                    }
                    Err(error) => {
                        return Err(create::Fail {
                            error: Self::io_error_to_vfs(&error),
                            wcc_data: Self::wcc_data(&dir_path, before),
                        });
                    }
                }
            }
        };

        if apply_attr.mode.is_some() {
            let default_gid = if created {
                Self::new_object_owner(&self.credentials(cred), &dir_meta).1
            } else {
                match Self::metadata(&child_path) {
                    Ok(meta) => meta.gid(),
                    Err(error) => {
                        return Err(create::Fail {
                            error,
                            wcc_data: Self::wcc_data(&dir_path, before),
                        });
                    }
                }
            };
            self.strip_sgid_for_non_dir(cred, default_gid, &mut apply_attr);
        }

        if created {
            if let Err(error) = self.chown_to_caller(&dir_path, &child_path, cred) {
                return Err(create::Fail { error, wcc_data: Self::wcc_data(&dir_path, before) });
            }
        }
        if let Err(error) = self.apply_set_attr(&child_path, &apply_attr, cred) {
            return Err(create::Fail { error, wcc_data: Self::wcc_data(&dir_path, before) });
        }

        let attr = match Self::metadata(&child_path) {
            Ok(meta) => Self::attr_from_metadata(&meta),
            Err(error) => {
                return Err(create::Fail { error, wcc_data: Self::wcc_data(&dir_path, before) });
            }
        };
        let handle = match self.handle_for_path(&child_path).await {
            Ok(handle) => handle,
            Err(error) => {
                return Err(create::Fail { error, wcc_data: Self::wcc_data(&dir_path, before) });
            }
        };

        Ok(create::Success {
            file: Some(handle),
            attr: Some(attr),
            wcc_data: Self::wcc_data(&dir_path, before),
        })
    }
}
