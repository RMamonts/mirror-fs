use nfs_mamont::auth::Credential;
use nfs_mamont::vfs::{self, mk_node};

use crate::auth;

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
        if let Err(error) = Self::ensure_name_allowed(&args.object.name) {
            return Err(mk_node::Fail { error, dir_wcc: EMPTY_WCC });
        }
        let dir = match self.resolve_dir_modify(creds, &args.object.dir) {
            Ok(dir) => dir,
            Err(OpError(error)) => return Err(mk_node::Fail { error, dir_wcc: EMPTY_WCC }),
        };

        let (kind, mut attr, device) = match args.what {
            mk_node::What::Char(attr, device) => (libc::S_IFCHR, attr, Some(device)),
            mk_node::What::Block(attr, device) => (libc::S_IFBLK, attr, Some(device)),
            mk_node::What::Socket(attr) => (libc::S_IFSOCK, attr, None),
            mk_node::What::Fifo(attr) => (libc::S_IFIFO, attr, None),
        };
        // Device nodes need `CAP_MKNOD`, which only a privileged caller has.
        if device.is_some() && !creds.privileged {
            return Err(mk_node::Fail { error: vfs::Error::Permission, dir_wcc: EMPTY_WCC });
        }

        let before = dir.wcc_before();

        let mut do_mk_node = || -> Result<mk_node::Success, OpError> {
            let default_gid = Self::new_object_owner(creds, &dir.meta).1;
            self.strip_sgid_for_non_dir(creds, default_gid, &mut attr);
            let node_path = dir.path.join(args.object.name.as_str());

            let c_path = Self::c_path(&node_path)?;
            let dev = device.map_or(0, |device| libc::makedev(device.major, device.minor));
            // The requested mode is applied exactly below; this one is subject to umask.
            let mode = kind | (attr.mode.unwrap_or(0o644) & 0o7777);
            // SAFETY: `c_path` is a valid NUL-terminated path.
            if unsafe { libc::mknod(c_path.as_ptr(), mode, dev) } != 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            self.chown_to_caller(&dir.meta, &node_path, creds)?;
            self.apply_set_attr(&node_path, &attr, creds)?;

            let node_meta = Self::metadata(&node_path)?;
            let attr = self.attr_from_metadata(&node_meta);
            let handle = self.handle_for_metadata(&node_path, &node_meta)?;

            Ok(mk_node::Success {
                file: Some(handle),
                attr: Some(attr),
                wcc_data: self.wcc_data(&dir.path, before),
            })
        };

        do_mk_node().map_err(|OpError(error)| mk_node::Fail {
            error,
            dir_wcc: self.wcc_data(&dir.path, before),
        })
    }
}
