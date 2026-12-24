use nfs_mamont::auth::Credential;
use nfs_mamont::vfs::{self, file, mk_node};

use crate::auth;
use crate::fs::MODE_FULL_MASK;

use super::{MirrorFS, MirrorInner, OpError, EMPTY_WCC};

impl mk_node::MkNode for MirrorFS {
    async fn mk_node(
        &self,
        args: mk_node::Args,
        cred: &Credential,
    ) -> Result<mk_node::Success, mk_node::Fail> {
        let creds = self.credentials(cred);
        self.run_blocking(move |inner| inner.mk_node_sync(args, &creds)).await
    }
}

impl MirrorInner {
    fn mk_node_sync(
        &self,
        args: mk_node::Args,
        creds: &auth::Credentials,
    ) -> Result<mk_node::Success, mk_node::Fail> {
        Self::ensure_name_allowed(&args.object.name)
            .map_err(|error| mk_node::Fail { error, dir_wcc: EMPTY_WCC })?;
        let dir = self
            .resolve_dir_for(creds, &args.object.dir, auth::Access::ModifyDir)
            .map_err(|err| mk_node::Fail { error: err.error, dir_wcc: err.wcc })?;

        let do_mk_node = || -> Result<mk_node::Success, OpError> {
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
            if device.is_some() && !creds.privileged {
                return Err(vfs::Error::Permission.into());
            }
            self.check_create_chown(&dir, file_type, &attr, creds)?;
            let node_path = dir.child_path(&args.object.name);
            let c_path = Self::c_path(&node_path)?;

            let mut attr = attr;
            let default_gid = Self::new_object_owner(creds, &dir.meta).1;
            self.strip_sgid_for_non_dir(creds, default_gid, &mut attr);

            let dev = device.map_or(0, |device| libc::makedev(device.major, device.minor));
            let mode = kind | (attr.mode.unwrap_or(0o644) & MODE_FULL_MASK);
            // SAFETY: `c_path` is a valid NUL-terminated path.
            if unsafe { libc::mknod(c_path.as_ptr(), mode, dev) } != 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            self.chown_to_caller(&dir.meta, &node_path, creds)?;
            Self::apply_set_attr(&node_path, &attr)?;

            let attr = self.attr_from_metadata(&Self::metadata(&node_path)?);
            let handle = self.handle_for_path(&node_path)?;

            Ok(mk_node::Success { file: Some(handle), attr: Some(attr), wcc_data: dir.wcc_data() })
        };

        do_mk_node().map_err(|OpError(error)| mk_node::Fail { error, dir_wcc: dir.wcc_data() })
    }
}
