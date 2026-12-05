use nfs_mamont::auth::Credential;
use nfs_mamont::vfs::{self, file, read_link};

use super::{MirrorFS, MirrorInner, OpError};

impl read_link::ReadLink for MirrorFS {
    async fn read_link(
        &self,
        args: read_link::Args,
        _cred: &Credential,
    ) -> Result<read_link::Success, read_link::Fail> {
        self.run_blocking(move |inner| inner.read_link_sync(args)).await
    }
}

impl MirrorInner {
    fn read_link_sync(&self, args: read_link::Args) -> Result<read_link::Success, read_link::Fail> {
        let link = match self.resolve(&args.file) {
            Ok(resolved) => resolved,
            Err(OpError(error)) => return Err(read_link::Fail { error, symlink_attr: None }),
        };

        let read_target = || -> Result<file::Path, OpError> {
            if !matches!(link.attr.file_type, file::Type::Symlink) {
                return Err(vfs::Error::InvalidArgument.into());
            }
            let target = std::fs::read_link(&link.path)?;
            let target_str = target.to_str().ok_or(vfs::Error::IO)?.to_owned();
            file::Path::new(target_str).map_err(|_| vfs::Error::InvalidArgument.into())
        };

        match read_target() {
            Ok(data) => Ok(read_link::Success { symlink_attr: Some(link.attr), data }),
            Err(OpError(error)) => Err(read_link::Fail { error, symlink_attr: Some(link.attr) }),
        }
    }
}
