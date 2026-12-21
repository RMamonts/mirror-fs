use nfs_mamont::auth::Credential;
use nfs_mamont::vfs::lookup;

use crate::auth;

use super::MirrorFS;

impl lookup::Lookup for MirrorFS {
    async fn lookup(
        &self,
        args: lookup::Args,
        cred: &Credential,
    ) -> Result<lookup::Success, lookup::Fail> {
        let parent = self
            .resolve_dir_for(cred, &args.parent, auth::Access::Search)
            .await
            .map_err(|err| lookup::Fail { error: err.error, dir_attr: err.wcc.after })?;
        let child_path = match args.name.as_str() {
            "." => parent.path.clone(),
            ".." => match self.dot_dot_path(&parent.path).await {
                Ok(path) => path,
                Err(error) => {
                    return Err(lookup::Fail { error, dir_attr: Some(parent.attr) });
                }
            },
            _ => parent.child_path(&args.name),
        };
        let child_meta = match Self::metadata(&child_path) {
            Ok(meta) => meta,
            Err(error) => {
                return Err(lookup::Fail { error, dir_attr: Some(parent.attr) });
            }
        };

        let child_handle = match self.handle_for_path(&child_path).await {
            Ok(handle) => handle,
            Err(error) => {
                return Err(lookup::Fail { error, dir_attr: Some(parent.attr) });
            }
        };

        Ok(lookup::Success {
            file: child_handle,
            file_attr: Some(Self::attr_from_metadata(&child_meta)),
            dir_attr: Some(parent.attr),
        })
    }
}
