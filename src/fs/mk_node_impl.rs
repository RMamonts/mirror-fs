use nfs_mamont::auth::Credential;
use nfs_mamont::vfs::{self, mk_node};

use super::MirrorFS;

impl mk_node::MkNode for MirrorFS {
    async fn mk_node(
        &self,
        args: mk_node::Args,
        cred: &Credential,
    ) -> Result<mk_node::Success, mk_node::Fail> {
        if let Err(error) = Self::ensure_name_allowed(&args.object.name) {
            return Err(mk_node::Fail {
                error,
                dir_wcc: vfs::WccData { before: None, after: None },
            });
        }
        if let Err(error) = self.require_dir_modify(cred, &args.object.dir).await {
            return Err(mk_node::Fail {
                error,
                dir_wcc: vfs::WccData { before: None, after: None },
            });
        }

        let (kind, mut attr, device) = match args.what {
            mk_node::What::Char(attr, device) => (libc::S_IFCHR, attr, Some(device)),
            mk_node::What::Block(attr, device) => (libc::S_IFBLK, attr, Some(device)),
            mk_node::What::Socket(attr) => (libc::S_IFSOCK, attr, None),
            mk_node::What::Fifo(attr) => (libc::S_IFIFO, attr, None),
        };
        // Device nodes need `CAP_MKNOD`, which only a privileged caller has.
        if device.is_some() && !self.credentials(cred).privileged {
            return Err(mk_node::Fail {
                error: vfs::Error::Permission,
                dir_wcc: vfs::WccData { before: None, after: None },
            });
        }

        let dir_path = match self.path_for_handle(&args.object.dir).await {
            Ok(path) => path,
            Err(error) => {
                return Err(mk_node::Fail {
                    error,
                    dir_wcc: vfs::WccData { before: None, after: None },
                });
            }
        };
        let dir_meta = match Self::metadata(&dir_path) {
            Ok(meta) => meta,
            Err(error) => {
                return Err(mk_node::Fail {
                    error,
                    dir_wcc: vfs::WccData { before: None, after: None },
                });
            }
        };
        let before = Some(Self::wcc_attr_from_metadata(&dir_meta));
        let default_gid = Self::new_object_owner(&self.credentials(cred), &dir_meta).1;
        self.strip_sgid_for_non_dir(cred, default_gid, &mut attr);
        let mut node_path = dir_path.clone();
        node_path.push(args.object.name.as_str());

        let c_path = match Self::c_path(&node_path) {
            Ok(path) => path,
            Err(error) => {
                return Err(mk_node::Fail { error, dir_wcc: Self::wcc_data(&dir_path, before) })
            }
        };
        let dev = device.map_or(0, |device| libc::makedev(device.major, device.minor));
        // The requested mode is applied exactly below; this one is subject to umask.
        let mode = kind | (attr.mode.unwrap_or(0o644) & 0o7777);
        // SAFETY: `c_path` is a valid NUL-terminated path.
        if unsafe { libc::mknod(c_path.as_ptr(), mode, dev) } != 0 {
            return Err(mk_node::Fail {
                error: Self::io_error_to_vfs(&std::io::Error::last_os_error()),
                dir_wcc: Self::wcc_data(&dir_path, before),
            });
        }
        if let Err(error) = self.chown_to_caller(&dir_path, &node_path, cred) {
            return Err(mk_node::Fail { error, dir_wcc: Self::wcc_data(&dir_path, before) });
        }
        if let Err(error) = self.apply_set_attr(&node_path, &attr, cred) {
            return Err(mk_node::Fail { error, dir_wcc: Self::wcc_data(&dir_path, before) });
        }

        let attr = match Self::metadata(&node_path) {
            Ok(meta) => Self::attr_from_metadata(&meta),
            Err(error) => {
                return Err(mk_node::Fail { error, dir_wcc: Self::wcc_data(&dir_path, before) })
            }
        };
        let handle = match self.handle_for_path(&node_path).await {
            Ok(handle) => handle,
            Err(error) => {
                return Err(mk_node::Fail { error, dir_wcc: Self::wcc_data(&dir_path, before) })
            }
        };

        Ok(mk_node::Success {
            file: Some(handle),
            attr: Some(attr),
            wcc_data: Self::wcc_data(&dir_path, before),
        })
    }
}
