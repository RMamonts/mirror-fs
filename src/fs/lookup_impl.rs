use nfs_mamont::auth::Credential;
use nfs_mamont::vfs::lookup;

use crate::auth;

use super::{MirrorFS, MirrorInner, OpError};

impl lookup::Lookup for MirrorFS {
    async fn lookup(
        &self,
        args: lookup::Args,
        cred: &Credential,
    ) -> Result<lookup::Success, lookup::Fail> {
        let creds = self.credentials(cred);
        self.run_blocking(move |inner| inner.lookup_sync(args, &creds)).await
    }
}

impl MirrorInner {
    fn lookup_sync(
        &self,
        args: lookup::Args,
        creds: &auth::Credentials,
    ) -> Result<lookup::Success, lookup::Fail> {
        let parent = match self.resolve(&args.parent) {
            Ok(resolved) => resolved,
            Err(OpError(error)) => return Err(lookup::Fail { error, dir_attr: None }),
        };

        let lookup_child = || -> Result<lookup::Success, OpError> {
            Self::validate_directory(&parent.attr)?;
            self.check_access(creds, &parent.meta, auth::Access::Search)?;

            let child_path = match args.name.as_str() {
                "." => parent.path.clone(),
                ".." => self.dot_dot_path(&parent.path),
                _ => parent.path.join(args.name.as_str()),
            };
            let child_meta = Self::metadata(&child_path)?;
            let child_handle = self.handle_for_metadata(&child_path, &child_meta)?;

            Ok(lookup::Success {
                file: child_handle,
                file_attr: Some(self.attr_from_metadata(&child_meta)),
                dir_attr: Some(parent.attr.clone()),
            })
        };

        lookup_child().map_err(|OpError(error)| lookup::Fail { error, dir_attr: Some(parent.attr) })
    }
}
