use nfs_mamont::auth::Credential;
use nfs_mamont::vfs::access;

use crate::auth;

use super::{MirrorFS, MirrorInner, OpError};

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
        let access_inner = || -> Result<access::Success, OpError> {
            let path = self.path_for_handle(&args.file)?;
            let meta = Self::metadata(&path)?;
            let attr = self.attr_from_metadata(&meta);
            let granted = self.authorizer.access3(creds, &attr, args.mask);
            Ok(access::Success { object_attr: Some(attr), access: granted })
        };
        access_inner().map_err(|OpError(error)| access::Fail { error, object_attr: None })
    }
}
