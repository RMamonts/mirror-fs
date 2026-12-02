use tokio::fs;

use nfs_mamont::auth::Credential;
use nfs_mamont::vfs::{self, rename};

use std::os::unix::fs::MetadataExt;

use crate::auth;

use super::MirrorFS;

impl rename::Rename for MirrorFS {
    async fn rename(
        &self,
        args: rename::Args,
        cred: &Credential,
    ) -> Result<rename::Success, rename::Fail> {
        if matches!(args.from.name.as_str(), "." | "..")
            || matches!(args.to.name.as_str(), "." | "..")
        {
            return Err(rename::Fail {
                error: vfs::Error::InvalidArgument,
                from_dir_wcc: vfs::WccData { before: None, after: None },
                to_dir_wcc: vfs::WccData { before: None, after: None },
            });
        }
        let from_dir = self
            .resolve_dir_for(cred, &args.from.dir, auth::Access::ModifyDir)
            .await
            .map_err(|err| rename::Fail {
                error: err.error,
                from_dir_wcc: err.wcc,
                to_dir_wcc: vfs::WccData { before: None, after: None },
            })?;
        let to_dir = self
            .resolve_dir_for(cred, &args.to.dir, auth::Access::ModifyDir)
            .await
            .map_err(|err| rename::Fail {
                error: err.error,
                from_dir_wcc: from_dir.wcc_data(),
                to_dir_wcc: err.wcc,
            })?;

        let from_path = from_dir.child_path(&args.from.name);
        let to_path = to_dir.child_path(&args.to.name);

        if from_path == to_path {
            return Ok(rename::Success {
                from_dir_wcc: from_dir.wcc_data(),
                to_dir_wcc: to_dir.wcc_data(),
            });
        }

        let from_meta = match Self::metadata(&from_path) {
            Ok(meta) => meta,
            Err(error) => {
                return Err(rename::Fail {
                    error,
                    from_dir_wcc: from_dir.wcc_data(),
                    to_dir_wcc: to_dir.wcc_data(),
                });
            }
        };

        if let Err(error) = self.check_sticky(cred, &from_dir.meta, from_meta.uid()).await {
            return Err(rename::Fail {
                error,
                from_dir_wcc: from_dir.wcc_data(),
                to_dir_wcc: to_dir.wcc_data(),
            });
        }
        // Reparenting a directory modifies its `..` entry, which requires write
        // permission on the moved directory itself.
        if from_meta.is_dir() && from_dir.path != to_dir.path {
            if let Err(error) = self.check_access(cred, &from_meta, auth::Access::Modify) {
                return Err(rename::Fail {
                    error,
                    from_dir_wcc: from_dir.wcc_data(),
                    to_dir_wcc: to_dir.wcc_data(),
                });
            }
        }

        if let Ok(target_meta) = Self::metadata(&to_path) {
            if let Err(error) = self.check_sticky(cred, &to_dir.meta, target_meta.uid()).await {
                return Err(rename::Fail {
                    error,
                    from_dir_wcc: from_dir.wcc_data(),
                    to_dir_wcc: to_dir.wcc_data(),
                });
            }
            let compatible = from_meta.is_dir() == target_meta.is_dir();
            if !compatible {
                return Err(rename::Fail {
                    error: vfs::Error::Exist,
                    from_dir_wcc: from_dir.wcc_data(),
                    to_dir_wcc: to_dir.wcc_data(),
                });
            }
            if target_meta.is_dir() {
                if let Ok(mut iter) = std::fs::read_dir(&to_path) {
                    if iter.next().is_some() {
                        return Err(rename::Fail {
                            error: vfs::Error::Exist,
                            from_dir_wcc: from_dir.wcc_data(),
                            to_dir_wcc: to_dir.wcc_data(),
                        });
                    }
                }
            }
            self.remove_cached_path(&to_path).await;
        }

        if let Err(error) = fs::rename(&from_path, &to_path).await {
            return Err(rename::Fail {
                error: Self::io_error_to_vfs(&error),
                from_dir_wcc: from_dir.wcc_data(),
                to_dir_wcc: to_dir.wcc_data(),
            });
        }

        if let Err(error) = self.rename_cached_path(&from_path, &to_path).await {
            return Err(rename::Fail {
                error,
                from_dir_wcc: from_dir.wcc_data(),
                to_dir_wcc: to_dir.wcc_data(),
            });
        }

        Ok(rename::Success { from_dir_wcc: from_dir.wcc_data(), to_dir_wcc: to_dir.wcc_data() })
    }
}
