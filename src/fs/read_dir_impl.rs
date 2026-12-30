use nfs_mamont::auth::Credential;
use nfs_mamont::vfs::{self, read_dir};

use crate::auth;

use super::{MirrorFS, MirrorInner};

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
        let dir = self
            .resolve_dir_for(creds, &args.dir, auth::Access::Read)
            .map_err(|err| read_dir::Fail { error: err.error, dir_attr: err.wcc.after })?;

        let verifier = Self::cookie_verifier_for_attr(&dir.attr);
        if !args.cookie.is_zero() && args.cookie_verifier != verifier {
            return Err(read_dir::Fail { error: vfs::Error::BadCookie, dir_attr: Some(dir.attr) });
        }

        let entries = match self.list_directory_entries(&dir.path) {
            Ok(entries) => entries,
            Err(error) => return Err(read_dir::Fail { error, dir_attr: Some(dir.attr) }),
        };

        let total_entries = entries.len();
        let start = args.cookie.raw() as usize;
        let mut used = 0u32;
        let mut result = Vec::new();
        for (index, (name, path, meta)) in entries.into_iter().enumerate().skip(start) {
            let estimated = (24 + name.as_str().len()) as u32;
            if !result.is_empty() && used.saturating_add(estimated) > args.count {
                break;
            }
            let attr = self.attr_from_metadata(&meta);
            let _ = self.handle_for_path(&path);
            result.push(read_dir::Entry {
                file_id: attr.file_id,
                file_name: name,
                cookie: read_dir::Cookie::new((index + 1) as u64),
            });
            used = used.saturating_add(estimated);
        }
        let eof = start >= total_entries || start.saturating_add(result.len()) >= total_entries;

        Ok(read_dir::Success {
            dir_attr: Some(dir.attr),
            cookie_verifier: verifier,
            entries: result,
            eof,
        })
    }
}
