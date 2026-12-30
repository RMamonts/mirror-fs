use nfs_mamont::auth::Credential;
use nfs_mamont::consts::nfsv3::NFS3_WRITEVERFSIZE;
use nfs_mamont::vfs::{self, read_dir, read_dir_plus};

use crate::auth;

use super::{MirrorFS, MirrorInner};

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
        let dir = self
            .resolve_dir_for(creds, &args.dir, auth::Access::Read)
            .map_err(|err| read_dir_plus::Fail { error: err.error, dir_attr: err.wcc.after })?;

        if !self.authorizer.allows(creds, &dir.attr, auth::Access::Search) {
            return Err(read_dir_plus::Fail {
                error: vfs::Error::Access,
                dir_attr: Some(dir.attr),
            });
        }

        let verifier = Self::cookie_verifier_for_attr(&dir.attr);
        if !args.cookie.is_zero() && args.cookie_verifier != verifier {
            return Err(read_dir_plus::Fail {
                error: vfs::Error::BadCookie,
                dir_attr: Some(dir.attr),
            });
        }

        let entries = match self.list_directory_entries(&dir.path) {
            Ok(entries) => entries,
            Err(error) => return Err(read_dir_plus::Fail { error, dir_attr: Some(dir.attr) }),
        };

        let start = args.cookie.raw() as usize;
        let mut used = 0u32;
        let mut result = Vec::new();
        for (index, (name, path, meta)) in entries.iter().cloned().enumerate().skip(start) {
            let estimated = (48 + name.as_str().len() + NFS3_WRITEVERFSIZE) as u32;
            if !result.is_empty() && used.saturating_add(estimated) > args.max_count {
                break;
            }
            let attr = self.attr_from_metadata(&meta);
            let handle = match self.handle_for_path(&path) {
                Ok(handle) => handle,
                Err(error) => return Err(read_dir_plus::Fail { error, dir_attr: Some(dir.attr) }),
            };
            result.push(read_dir_plus::Entry {
                file_id: attr.file_id,
                file_name: name,
                cookie: read_dir::Cookie::new((index + 1) as u64),
                file_attr: Some(attr),
                file_handle: Some(handle),
            });
            used = used.saturating_add(estimated);
        }

        Ok(read_dir_plus::Success {
            dir_attr: Some(dir.attr),
            cookie_verifier: verifier,
            eof: start >= entries.len() || start.saturating_add(result.len()) >= entries.len(),
            entries: result,
        })
    }
}
