use nfs_mamont::auth::Credential;
use nfs_mamont::vfs::{self, file, mk_node};

use crate::auth;
use crate::fs::MODE_FULL_MASK;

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
        let dir = self
            .resolve_dir_for(cred, &args.object.dir, auth::Access::ModifyDir)
            .await
            .map_err(|err| mk_node::Fail { error: err.error, dir_wcc: err.wcc })?;

        let (kind, file_type, attr, device) = match args.what {
            mk_node::What::Char(attr, device) => {
                (libc::S_IFCHR, file::Type::CharacterDevice, attr, Some(device))
            }
            mk_node::What::Block(attr, device) => {
                (libc::S_IFBLK, file::Type::BlockDevice, attr, Some(device))
            }
            mk_node::What::Socket(attr) => (libc::S_IFSOCK, file::Type::Socket, attr, None),
            mk_node::What::Fifo(attr) => (libc::S_IFIFO, file::Type::Fifo, attr, None),
        };

        // Device nodes need `CAP_MKNOD`, which only a privileged caller has.
        if device.is_some() && !self.credentials(cred).privileged {
            return Err(mk_node::Fail { error: vfs::Error::Permission, dir_wcc: dir.wcc_data() });
        }
        if let Err(error) = self.check_create_chown(&dir, file_type, &attr, cred) {
            return Err(mk_node::Fail { error, dir_wcc: dir.wcc_data() });
        }
        let node_path = dir.child_path(&args.object.name);

        let c_path = match Self::c_path(&node_path) {
            Ok(path) => path,
            Err(error) => return Err(mk_node::Fail { error, dir_wcc: dir.wcc_data() }),
        };

        let mut attr = attr;
        let default_gid = Self::new_object_owner(&self.credentials(cred), &dir.meta).1;
        self.strip_sgid_for_non_dir(cred, default_gid, &mut attr);

        let dev = device.map_or(0, |device| libc::makedev(device.major, device.minor));
        let mode = kind | (attr.mode.unwrap_or(0o644) & MODE_FULL_MASK);
        // SAFETY: `c_path` is a valid NUL-terminated path.
        if unsafe { libc::mknod(c_path.as_ptr(), mode, dev) } != 0 {
            return Err(mk_node::Fail {
                error: Self::io_error_to_vfs(&std::io::Error::last_os_error()),
                dir_wcc: dir.wcc_data(),
            });
        }
        if let Err(error) = self.chown_to_caller(&dir.meta, &node_path, cred) {
            return Err(mk_node::Fail { error, dir_wcc: dir.wcc_data() });
        }
        if let Err(error) = Self::apply_set_attr(&node_path, &attr) {
            return Err(mk_node::Fail { error, dir_wcc: dir.wcc_data() });
        }

        let attr = match Self::metadata(&node_path) {
            Ok(meta) => self.attr_from_metadata(&meta),
            Err(error) => return Err(mk_node::Fail { error, dir_wcc: dir.wcc_data() }),
        };
        let handle = match self.handle_for_path(&node_path).await {
            Ok(handle) => handle,
            Err(error) => return Err(mk_node::Fail { error, dir_wcc: dir.wcc_data() }),
        };

        Ok(mk_node::Success { file: Some(handle), attr: Some(attr), wcc_data: dir.wcc_data() })
    }
}
