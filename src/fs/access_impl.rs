use nfs_mamont::auth::Credential;
use nfs_mamont::vfs::access;

use crate::auth;

use super::{MirrorFS, MirrorInner};

impl access::Access for MirrorFS {
    async fn access(
        &self,
        args: access::Args,
        cred: &Credential,
    ) -> Result<access::Success, access::Fail> {
        let creds = self.credentials(cred);
        self.run_blocking(move |inner| inner.access_sync(args, &creds)).await
    }
}

impl MirrorInner {
    fn access_sync(
        &self,
        args: access::Args,
        creds: &auth::Credentials,
    ) -> Result<access::Success, access::Fail> {
        let resolved =
            self.resolve(&args.file).map_err(|error| access::Fail { error, object_attr: None })?;
        let granted = self.authorizer.access3(creds, &resolved.attr, args.mask);
        Ok(access::Success { object_attr: Some(resolved.attr), access: granted })
    }
}
