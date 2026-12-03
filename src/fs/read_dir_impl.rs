use nfs_mamont::auth::Credential;
use nfs_mamont::vfs::{self, read_dir};

use crate::auth;
use crate::fs_map::ObjectKey;

use super::{MirrorFS, MirrorInner, OpError};

impl read_dir::ReadDir for MirrorFS {
    async fn read_dir(
        &self,
        args: read_dir::Args,
        cred: &Credential,
    ) -> Result<read_dir::Success, read_dir::Fail> {
        let creds = self.credentials(cred);
        self.run_blocking(move |inner| inner.read_dir_sync(args, &creds)).await
    }
}

impl MirrorInner {
    fn read_dir_sync(
        &self,
        args: read_dir::Args,
        creds: &auth::Credentials,
    ) -> Result<read_dir::Success, read_dir::Fail> {
        let dir = match self.resolve_read(creds, &args.dir) {
            Ok(dir) => dir,
            Err(OpError(error)) => return Err(read_dir::Fail { error, dir_attr: None }),
        };

        let read_entries = || -> Result<read_dir::Success, OpError> {
            Self::validate_directory(&dir.attr)?;

            let verifier = Self::cookie_verifier_for_attr(&dir.attr);
            if !args.cookie.is_zero() && args.cookie_verifier != verifier {
                return Err(vfs::Error::BadCookie.into());
            }

            let entries = self.list_directory_entries(&dir.path)?;
            let total_entries = entries.len();
            let start = args.cookie.raw() as usize;
            let mut used = 0u32;
            let mut result = Vec::new();
            let mut batch = Vec::new();
            for (index, (name, path, meta)) in entries.into_iter().enumerate().skip(start) {
                let estimated = (24 + name.as_str().len()) as u32;
                if !result.is_empty() && used.saturating_add(estimated) > args.count {
                    break;
                }
                let attr = self.attr_from_metadata(&meta);
                batch.push((path, ObjectKey::from_metadata(&meta)));
                result.push(read_dir::Entry {
                    file_id: attr.file_id,
                    file_name: name,
                    cookie: read_dir::Cookie::new((index + 1) as u64),
                });
                used = used.saturating_add(estimated);
            }
            let _ = self.handles_for_paths(&batch);
            let eof = start >= total_entries || start.saturating_add(result.len()) >= total_entries;

            Ok(read_dir::Success {
                dir_attr: Some(dir.attr.clone()),
                cookie_verifier: verifier,
                entries: result,
                eof,
            })
        };

        read_entries().map_err(|OpError(error)| read_dir::Fail { error, dir_attr: Some(dir.attr) })
    }
}
