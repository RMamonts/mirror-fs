use nfs_mamont::auth::Credential;
use nfs_mamont::vfs::get_attr;

use super::{MirrorFS, MirrorInner, OpError};

impl get_attr::GetAttr for MirrorFS {
    async fn get_attr(
        &self,
        args: get_attr::Args,
        _cred: &Credential,
    ) -> Result<get_attr::Success, get_attr::Fail> {
        self.run_blocking(move |inner| inner.get_attr_sync(args)).await
    }
}

impl MirrorInner {
    fn get_attr_sync(&self, args: get_attr::Args) -> Result<get_attr::Success, get_attr::Fail> {
        let inner = || -> Result<get_attr::Success, OpError> {
            let resolved = self.resolve(&args.file)?;
            Ok(get_attr::Success { object: resolved.attr })
        };
        inner().map_err(|OpError(error)| get_attr::Fail { error })
    }
}
