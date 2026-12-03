use nfs_mamont::auth::Credential;
use nfs_mamont::consts::nfsv3::NFS3_WRITEVERFSIZE;
use nfs_mamont::vfs::{self, read_dir, read_dir_plus};

use crate::auth;
use crate::fs_map::ObjectKey;

use super::{MirrorFS, MirrorInner, OpError};

impl read_dir_plus::ReadDirPlus for MirrorFS {
    async fn read_dir_plus(
        &self,
        args: read_dir_plus::Args,
        cred: &Credential,
    ) -> Result<read_dir_plus::Success, read_dir_plus::Fail> {
        let creds = self.credentials(cred);
        self.run_blocking(move |inner| inner.read_dir_plus_sync(args, &creds)).await
    }
}

impl MirrorInner {
    fn read_dir_plus_sync(
        &self,
        args: read_dir_plus::Args,
        creds: &auth::Credentials,
    ) -> Result<read_dir_plus::Success, read_dir_plus::Fail> {
        let dir = match self.resolve_read(creds, &args.dir) {
            Ok(dir) => dir,
            Err(OpError(error)) => return Err(read_dir_plus::Fail { error, dir_attr: None }),
        };
        if let Err(error) = self.check_access(creds, &dir.meta, auth::Access::Search) {
            return Err(read_dir_plus::Fail { error, dir_attr: None });
        }

        let read_entries = || -> Result<read_dir_plus::Success, OpError> {
            Self::validate_directory(&dir.attr)?;

            let verifier = Self::cookie_verifier_for_attr(&dir.attr);
            if !args.cookie.is_zero() && args.cookie_verifier != verifier {
                return Err(vfs::Error::BadCookie.into());
            }

            let entries = self.list_directory_entries(&dir.path)?;
            let total_entries = entries.len();
            let start = args.cookie.raw() as usize;
            let mut used = 0u32;
            let mut page = Vec::new();
            let mut batch = Vec::new();
            for (index, (name, path, meta)) in entries.into_iter().enumerate().skip(start) {
                let estimated = (48 + name.as_str().len() + NFS3_WRITEVERFSIZE) as u32;
                if !page.is_empty() && used.saturating_add(estimated) > args.max_count {
                    break;
                }
                let attr = self.attr_from_metadata(&meta);
                batch.push((path, ObjectKey::from_metadata(&meta)));
                page.push((index, name, attr));
                used = used.saturating_add(estimated);
            }

            let handles = self.handles_for_paths(&batch);
            let mut result = Vec::with_capacity(page.len());
            for ((index, name, attr), handle_res) in page.into_iter().zip(handles) {
                let handle = handle_res?;
                result.push(read_dir_plus::Entry {
                    file_id: attr.file_id,
                    file_name: name,
                    cookie: read_dir::Cookie::new((index + 1) as u64),
                    file_attr: Some(attr),
                    file_handle: Some(handle),
                });
            }

            Ok(read_dir_plus::Success {
                dir_attr: Some(dir.attr.clone()),
                cookie_verifier: verifier,
                eof: start >= total_entries || start.saturating_add(result.len()) >= total_entries,
                entries: result,
            })
        };

        read_entries()
            .map_err(|OpError(error)| read_dir_plus::Fail { error, dir_attr: Some(dir.attr) })
    }
}
